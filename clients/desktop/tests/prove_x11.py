#!/usr/bin/env python3
"""Replay the read-only viewer against a synthetic easld board in a private Xvfb."""

import argparse
import atexit
from contextlib import ExitStack, contextmanager
import ctypes
import hashlib
from itertools import groupby
import json
import math
import os
from pathlib import Path
import random
import re
import select
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

from PIL import Image, ImageChops, ImageDraw


REVISION = 19
DPI = 96
STAMP = "2025-10-09T08:53:20Z"
MISSING_BOARD = "brd_00000000000000000000"
# The colors from src/palette.rs that the checks sample: "edge" is a titled tile's hairline, "outline" a group's frame,
# the edge of a tile without its title, or a shape's bounds, and "focus" the highlighted drawer row.
COLORS = {
    "background": (0x08, 0x08, 0x08),
    "group": (0x10, 0x10, 0x10),
    "body": (0x19, 0x19, 0x19),
    "header": (0x24, 0x24, 0x24),
    "edge": (0x30, 0x30, 0x30),
    "selected": (0xa4, 0xc9, 0xff),
    "error": (0x2b, 0x14, 0x14),
    "outline": (0x73, 0x73, 0x73),
    "ink": (0xed, 0xed, 0xed),
    "stale": (0xff, 0xb3, 0x40),
    "panel": (0x10, 0x10, 0x10),
    "focus": (0x2e, 0x2e, 0x2e),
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


SIGNALS = (signal.SIGHUP, signal.SIGINT, signal.SIGTERM)


class Interrupts:
    """SIGHUP, SIGINT, and SIGTERM stop a proof with one KeyboardInterrupt, raised only where the proof can clean up.

    Inside `with interrupts:`, a signal waits until the outermost such block ends, so that a child the block starts is
    already on its sandbox's list to stop, a thread it starts is on an exit stack and its sandbox's list to stop, and a
    stop or file the block begins is complete. A signal that comes while the proof handles an earlier error, as when it
    cleans up after one, or that waits in a block an error leaves, does not raise: that error already stops the proof,
    and its cleanup runs to the end. Only the first signal counts, so that another cannot cut short the cleanup the
    first one started.
    """

    def __init__(self):
        self.received, self.raised, self.held, self.handling = None, False, 0, False

    def handle(self, signum, _frame):
        self.received = self.received or signal.Signals(signum)
        if not self.held:
            self.interrupt(sys.exc_info()[1] is not None)

    def interrupt(self, failing):
        if self.received and not self.raised and not failing:
            self.raised = True
            raise KeyboardInterrupt(f"proof interrupted by {self.received.name}")

    def __enter__(self):
        if not self.held:
            self.handling = sys.exc_info()[1] is not None
        self.held += 1

    def __exit__(self, exc_type, _exc, _traceback):
        self.held -= 1
        if not self.held:
            self.interrupt(self.handling or exc_type is not None)

    def commit(self):
        """Ignore every signal from now on, including one that waits in the current block: the proof has published
        its pass, so it exits 0."""
        self.raised = True
        for signum in SIGNALS:
            signal.signal(signum, signal.SIG_IGN)


interrupts = Interrupts()


def isolate():
    """Move this process, and so every child it starts, into new user, network, and mount namespaces, with the same
    user and group IDs inside.

    Xvfb listens only on an abstract socket, which belongs to this network namespace and goes away with Xvfb, even if
    Xvfb is killed. So the proof's display can't collide with another on the host or leave a socket in /tmp. An X11
    client that the abstract socket refuses, as once Xvfb has exited, tries /tmp/.X11-unix next, so an empty, read-only
    file system covers that directory in this mount namespace, and no client of the proof can reach a host display.
    The rest of /tmp stays the host's, so without /tmp/.X11-unix the proof stops here: there is nothing to cover, and a
    host display could create the directory later.
    """
    uid, gid = os.getuid(), os.getgid()
    libc = ctypes.CDLL(None, use_errno=True)
    # CLONE_NEWUSER | CLONE_NEWNET | CLONE_NEWNS, from <sched.h>. The process must not have started a thread yet.
    if libc.unshare(0x10000000 | 0x40000000 | 0x00020000):
        raise SystemExit(f"cannot create private namespaces: {os.strerror(ctypes.get_errno())}")
    for name, value in (("setgroups", "deny"), ("uid_map", f"{uid} {uid} 1"), ("gid_map", f"{gid} {gid} 1")):
        (Path("/proc/self") / name).write_text(value)
    # MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC, from <sys/mount.h>. No mount made here reaches the host: in a mount
    # namespace that a new user namespace owns, the host's shared mounts become slaves.
    if libc.mount(b"tmpfs", b"/tmp/.X11-unix", b"tmpfs", 0x1 | 0x2 | 0x4 | 0x8, None):
        raise SystemExit(f"cannot cover /tmp/.X11-unix: {os.strerror(ctypes.get_errno())}")


# Every scratch directory made and not yet removed. The list is the proof's owner of them: `scratch_dir` removes its
# directory when its block ends, and an exit handler removes any that are left, so one signal cannot leave one behind.
scratch_dirs = []

# Walks `remove_tree` makes over a tree whose children keep vanishing underneath it, before it gives up.
REMOVE_WALKS = 4


def remove_tree(path):
    """Remove `path` with its contents. A child that vanishes while `rmtree` walks the tree raises FileNotFoundError, as
    does a missing `path`, so only a `path` that is no longer there counts as removed; otherwise walk it again, and
    raise the error if a few walks do not finish. Any other error propagates at once."""
    for walk in range(REMOVE_WALKS):
        try:
            shutil.rmtree(path)
            return
        except FileNotFoundError:
            if not os.path.lexists(path):
                return
            if walk == REMOVE_WALKS - 1:
                raise


def remove_scratch_dirs():
    """Remove each scratch directory still on the list, with its contents, and take it off the list only once it is
    gone. A signal waits while the directories are removed."""
    with interrupts:
        for path in list(scratch_dirs):
            remove_tree(path)
            scratch_dirs.remove(path)


def remove_scratch_dirs_at_exit():
    # The proof is over, so no signal needs to stop it now, and one that waited cannot cut the removal short.
    interrupts.commit()
    remove_scratch_dirs()


atexit.register(remove_scratch_dirs_at_exit)


@contextmanager
def scratch_dir():
    """A new private directory in /tmp, removed with its contents when the block ends, or else when the proof exits. A
    signal waits while the directory is made, so that it is on the list from the moment it exists. The one signal
    that stops the proof can interrupt only one of the two removals, so the other still runs."""
    with interrupts:
        path = Path(tempfile.mkdtemp(prefix="easl-viewer-proof-", dir="/tmp"))
        scratch_dirs.append(path)
    try:
        yield path
    finally:
        remove_scratch_dirs()


def say(line):
    """Print `line`. If the print fails or a signal interrupts it, stdout then goes to /dev/null, so that exiting
    neither blocks on the same pipe nor fails on it again."""
    try:
        print(line, flush=True)
    except BaseException:
        devnull = os.open(os.devnull, os.O_WRONLY)
        os.dup2(devnull, sys.stdout.fileno())
        os.close(devnull)
        raise


def publish(path, value):
    """Replace `path` with `value` in one step, so a reader finds the earlier file or the new one, never part of one."""
    pending = path.with_name(f".{path.name}.pending")
    # A signal waits until the file is replaced. A failure leaves no pending file behind, and the replace is the last
    # step, so once it succeeds, nothing can fail the publish.
    with interrupts:
        try:
            save_json(pending, value)
            pending.replace(path)
        except BaseException:
            pending.unlink(missing_ok=True)
            raise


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
        # Each child the sandbox started and has not yet reaped, in start order.
        self.children = []
        # Each relay started in the sandbox, closed or not.
        self.wires = []

    def __enter__(self):
        return self

    def __exit__(self, *_):
        # Stops a child whose own `with` never began, as when a signal came between its start and that `with`, and a
        # relay whose exit stack lost it, as when a signal came as the stack took it off to close it.
        with interrupts:
            for wire in reversed(self.wires):
                wire.close()
            for proc in reversed(list(self.children)):
                self.stop(proc)

    def normalize(self, text):
        text = text.replace(str(self.scratch), "<scratch>")
        for identity, label in self.identities.items():
            text = text.replace(identity, label)
        return text

    @contextmanager
    def child(self, name, *command, env=None, **options):
        log = self.scratch / f"{name}.log"
        with log.open("wb") as stderr, interrupts:
            proc = subprocess.Popen(command, cwd=self.cwd, env=self.env if env is None else env,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=stderr,
                                    start_new_session=True, **options)
            self.children.append(proc)
        try:
            yield proc, log
        finally:
            with interrupts:
                self.stop(proc)
                if self.out is not None:
                    (self.out / log.name).write_text(self.normalize(log.read_text(errors="replace")),
                                                     encoding="utf-8")

    def stop(self, proc):
        """Stop `proc` with SIGTERM, or SIGKILL if it still runs 4 s later."""
        with interrupts:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            if proc in self.children:
                self.children.remove(proc)

    def run(self, *command, env=None, **options):
        # A signal waits for the command, which has at most 4 s, so that it never outlives the proof.
        with interrupts:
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

    def x11(self, stack, screen=(1280, 880)):
        server_auth, client_auth = (self.scratch / name for name in ("server.auth", "client.auth"))
        cookie = os.urandom(16).hex()

        def auth(path, display):
            self.run("xauth", "-q", "-f", path, "source", "-", check=True,
                     input=f"add {display} MIT-MAGIC-COOKIE-1 {cookie}\n".encode())

        # Xvfb reads the cookie from its auth file; clients need a separate record keyed by its display.
        auth(server_auth, ":0")
        read_fd, write_fd = os.pipe()
        # A signal waits until Xvfb reports its display, or for at most 8 s, so that Xvfb has started when it stops.
        with os.fdopen(read_fd, "rb", buffering=0) as ready, interrupts:
            try:
                # With -displayfd, Xvfb makes no lock file. Without the unix listener, its one socket is abstract.
                stack.enter_context(self.child("xvfb", "Xvfb", "-displayfd", str(write_fd),
                                               "-screen", "0", "{}x{}x24".format(*screen), "-dpi", str(DPI), "-noreset",
                                               "-nolisten", "unix", "-nolisten", "tcp", "-auth", server_auth,
                                               pass_fds=(write_fd,)))
            finally:
                os.close(write_fd)
            deadline, report = time.monotonic() + 8, b""
            while not report.endswith(b"\n"):
                require(select.select([ready], [], [], max(0, deadline - time.monotonic()))[0],
                        "Xvfb did not report a display")
                chunk = ready.read(16)
                require(chunk, "Xvfb closed without a display number")
                report += chunk
        number = report.strip().decode("ascii")
        require(number.isdecimal(), f"Xvfb reported display {number!r}")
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
    def __init__(self, sandbox, env, process, scale=1):
        """The viewer's one window, at GPUI_X11_SCALE_FACTOR `scale`: 960 × 660 logical pixels, `scale` device pixels
        each. Its size and every point on it are in device pixels."""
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
        require((self.width, self.height) == (round(960 * scale), round(660 * scale)),
                f"unexpected window size {self.width}x{self.height}")
        self.canvas_height = self.height - round(44 * scale)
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


def contrast(a, b):
    """The WCAG 2 contrast ratio of two sRGB pixels, from 1 to 21."""
    def luminance(rgb):
        r, g, b = (c / 12.92 if c <= .04045 else ((c + .055) / 1.055) ** 2.4 for c in (v / 255 for v in rgb))
        return .2126 * r + .7152 * g + .0722 * b

    high, low = sorted(map(luminance, (a, b)), reverse=True)
    return (high + .05) / (low + .05)


# Where a tile's edge crosses what it sits on, in board units: a point on the edge, the outward direction, and the
# ground there. Without titles, below 50%, the edge is all that shows a tile is there to select.
OVERVIEW_EDGES = {
    "back's top edge over the group": ((300, 136), (0, -1), "group"),
    "front's left edge over the back tile": ((344, 300), (-1, 0), "body"),
}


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
                "outline over tile": ((410, 360), "outline"),
                "right edge inside": ((703, 358), "edge"),
                "right edge outside": ((704, 358), "group"),
                "bottom edge inside": ((595, 467), "edge"),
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
        if not detail:
            for name, (world, (dx, dy), ground) in OVERVIEW_EDGES.items():
                x0, y0 = project(*world)
                outside = image.getpixel((math.floor(x0 + 3 * dx), math.floor(y0 + 3 * dy)))
                require(match(outside, ground), f"{name}: expected {ground} 3 px outside, got {outside}")
                # The tile's edge is the 1 px line that stands out most from the ground within 2 px of where the
                # camera puts it; GPUI rounds each edge to a whole pixel.
                ratio, edge = max((contrast(rgb, outside), rgb) for rgb in (
                    image.getpixel((math.floor(x0 + k * dx), math.floor(y0 + k * dy))) for k in range(-2, 3)))
                require(ratio >= 3, f"{zoom:g}x: {name} is {edge} on {outside}, {ratio:.2f}:1, under 3:1")
                readings[name] = dict(edge=edge, ground=outside, contrast=round(ratio, 2))
        if zoom == 0.25:
            # Without its title a tile is square, so a point 1.5 px inside its corner is the tile, not the group that
            # a rounded corner would show.
            corner = image.getpixel((math.floor(right - 1.5), math.floor(top + 1.5)))
            require(not match(corner, "group"), f"overview tile corner must be square, got {corner}")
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


# A tile header's height in src/viewer.rs, and PREVIEW_HEIGHT there: the least height that holds the header and the
# whole preview line inside the tile's 1 px edge.
TILE_HEADER = 26
PREVIEW_HEIGHT = 50


def prove_preview_cutoff(box, display, viewer, endpoint, receipt):
    """At 100% and at 50%, a tile PREVIEW_HEIGHT px tall shows all of the preview a tall tile shows, and one 1 px
    shorter shows none of it."""
    root = box.scratch / "cutoff"
    root.mkdir()
    # For each zoom, a tall tile, one at the cutoff, and one under it. The board fits at 100%, and its even size and
    # positions keep every edge and line on a whole pixel at both zooms.
    frames = {
        (1, "tall"): (0, 0, 200, 120),
        (1, "cutoff"): (0, 140, 200, PREVIEW_HEIGHT),
        (1, "under"): (0, 210, 200, PREVIEW_HEIGHT - 1),
        (.5, "tall"): (240, 0, 200, 240),
        (.5, "cutoff"): (240, 260, 200, 2 * PREVIEW_HEIGHT),
        (.5, "under"): (240, 382, 200, 2 * (PREVIEW_HEIGHT - 1)),
    }
    cards = [card(f"obj_{role}_{round(zoom * 100)}", "note", bounds, index + 1, 1, title=role.title(),
                  markdown="gypqjy Alpha") for index, ((zoom, role), bounds) in enumerate(frames.items())]
    # Under its header a tile shows whole rows of body text: one 34 + 16 × k px tall shows k rows of a six-line note, and
    # one 1 px shorter shows k - 1.
    rows = {"tall": (480, 0, 200, 240), "three": (480, 260, 200, 82), "under": (480, 360, 200, 81)}
    cards += [card(f"obj_rows_{role}", "note", bounds, 10 + index, 1, title=role.title(),
                   markdown="\n".join(["gypqjy Alphabet", "Bravo quebec", "jumpy pigs", "yoyo gypsy", "ghi jkl",
                                       "mno pqr"])) for index, (role, bounds) in enumerate(rows.items())]
    board = seed(box.home, root, cards)
    require(rpc(endpoint, "board.open", root=str(root)) == dict(board=board, root=str(root), objects=len(cards)),
            "cutoff board did not open")
    layout = PerfBoard(cards)
    stats = receipt["viewers"]["preview-cutoff"] = {"expected_failures": 0}
    started = time.monotonic()
    with box.child("preview-cutoff", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
        window = Window(box, display, proc)

        def previews(camera):
            scale, dx, dy = camera
            require(scale in (1, .5) and dx.is_integer() and dy.is_integer(), f"cutoff camera {camera}")

            def preview(image, role):
                # Below the 1 px edge and the header, inside the side edges and clear of the rounded corners.
                x, y, w, h = (round(v * scale + d) for v, d in zip(frames[scale, role], (dx, dy, 0, 0)))
                return image.crop((x + 9, y + 1 + TILE_HEADER, x + w - 9, y + h - 1))

            def ink_rows(crop):
                return [row for row in range(crop.height)
                        if any(not match(crop.getpixel((col, row)), "body") for col in range(crop.width))]

            def check(image):
                tall, cutoff, under = (preview(image, role) for role in ("tall", "cutoff", "under"))
                rows = ink_rows(tall)
                require(len(rows) >= 8, f"{scale:g}x: the tall tile shows no preview: ink rows {rows}")
                require(rows[-1] < cutoff.height,
                        f"{scale:g}x: the tall tile's preview reaches row {rows[-1]} under its header, past the "
                        f"{cutoff.height} rows inside a {PREVIEW_HEIGHT} px tile")
                require(ImageChops.difference(tall.crop((0, 0, *cutoff.size)), cutoff).getbbox() is None,
                        f"{scale:g}x: a {PREVIEW_HEIGHT} px tile shows less of its preview than a tall tile")
                cut = ink_rows(under)
                require(not cut, f"{scale:g}x: a {PREVIEW_HEIGHT - 1} px tile shows {len(cut)} of the preview's "
                                 f"{len(rows)} ink rows")
                return dict(zoom=scale, preview_ink_rows=[rows[0], rows[-1]], rows_inside_cutoff_tile=cutoff.height)

            return check

        def row_cutoff(camera):
            scale, dx, dy = camera
            require(scale == 1 and dx.is_integer() and dy.is_integer(), f"row cutoff camera {camera}")

            def check(image):
                crops = {}
                for role, (x, y, w, h) in rows.items():
                    x, y = round(x + dx), round(y + dy)
                    crops[role] = image.crop((x + 9, y + 1 + TILE_HEADER, x + w - 9, y + h - 1))
                shown = dict(tall=6, three=3, under=2)
                for role, crop in crops.items():
                    filled, gap = body_slots(crop)
                    require(filled == set(range(shown[role])) and not gap,
                            f"the {role} tile shows body rows {sorted(filled)} with ink in the gap at {gap}, not "
                            f"{shown[role]} whole rows")
                    # What it shows is what the tall tile shows, row for row, and the rest of it is bare.
                    height = ROW_GAP + ROW_HEIGHT * shown[role]
                    require(ImageChops.difference(crops["tall"].crop((0, 0, crop.width, height)),
                                                  crop.crop((0, 0, crop.width, height))).getbbox() is None,
                            f"the {role} tile's rows differ from the tall tile's")
                return dict(rows={role: shown[role] for role in crops})

            return check

        camera = layout.fit(window)
        frame(window, receipt, "22a-preview-cutoff-100", previews(camera), started)
        started = time.monotonic()
        frame(window, receipt, "22c-row-cutoff-100", row_cutoff(camera), started)
        started = time.monotonic()
        window.xdo("key", "3")
        frame(window, receipt, "22b-preview-cutoff-50", previews(layout.after(window, camera, "3")), started)
        window.quit()
        loads, failures = status(log, stats)
        require(len(loads) == 1 and not failures and f"board={board} revision={REVISION} objects={len(cards)} "
                in loads[0], "cutoff snapshot identity")


# Real arrows, shapes, and tile bodies. At 100% the board fits with every tile and shape on the grid below; the host
# routes the arrows that bind tiles when it loads the board, so their frames come from `board.get`. The proof places
# each arrow's ends from its bindings as the host does, checks that `board.get` bounds that route, and then looks for
# that route on screen. A free point left of the code tile is bound to one of its lines. Two short captioned arrows
# pointing opposite ways, far enough apart that neither's head reaches the other at 25%, a text shape that must wrap,
# a one-point ink stroke, and a note whose first line is narrow letters each have a spot right of the rest; so does an
# archived question, whose labeled arrow must draw nothing. The board is 904 wide, so that the camera lands on whole
# pixels at 50% and 25%.
FIDELITY_CARDS = [
    card("obj_left", "note", (0, 0, 240, 140), 1, 1, title="Left",
         markdown="alpha one\n\nbravo two\ncharlie three\n# delta four\n> echo five"),
    card("obj_right", "note", (480, 40, 240, 140), 2, 1, title="Right",
         markdown=" ".join(f"word{n}" for n in range(1, 90))),
    card("obj_code", "code", (0, 260, 240, 120), 3, 1, path="clients/desktop/src/viewer.rs",
         symbol="fn card(object, frame)", range={"start": 380, "end": 492}, caption="Where tiles paint"),
    card("obj_ask", "question", (480, 420, 240, 130), 4, 1, question="Pick one?", status="open", archived=False,
         options=[dict(id=key, label=label) for key, label in (("a", "Ship now"), ("b", "Wait"), ("c", "Cancel"))],
         recommended="a"),
    card("obj_reads", "arrow", (240, 90, 240, 0), 10, 1,
         **{"from": dict(object="obj_left"), "to": dict(object="obj_right")}, label="reads"),
    card("obj_feeds", "arrow", (240, 160, 240, 100), 11, 1,
         **{"from": dict(object="obj_code"), "to": dict(object="obj_right")}, relation="feeds"),
    card("obj_asks", "arrow", (240, 320, 240, 160), 12, 1,
         **{"from": dict(object="obj_code"), "to": dict(object="obj_ask")}, route="orthogonal", label="asks"),
    card("obj_drops", "arrow", (120, 150, 0, 100), 13, 1,
         **{"from": dict(object="obj_left"), "to": dict(object="obj_code")}, route="avoid"),
    card("obj_line", "arrow", (-24, 322, 18, 54), 18, 1,
         **{"from": dict(point=[-24, 322]), "to": dict(object="obj_code", lines={"start": 382, "end": 382})}),
    card("obj_box", "shape", (500, 200, 200, 70), 14, 1, kind="rect", text="Rect label", fill="semi"),
    card("obj_oval", "shape", (500, 300, 200, 90), 15, 1, kind="ellipse", text="Ellipse label", fill="solid"),
    card("obj_words", "shape", (260, 10, 150, 28), 16, 1, kind="text", text="Free text"),
    card("obj_scribble", "shape", (20, 420, 160, 80), 17, 1, kind="ink",
         points=[[0, 70, .5], [40, 10, .5], [80, 70, .5], [120, 10, .5], [160, 70, .5]]),
    card("obj_toward", "arrow", (780, 40, 64, 0), 19, 1,
         **{"from": dict(point=[780, 40]), "to": dict(point=[844, 40])}, label="describes dependency"),
    card("obj_away", "arrow", (780, 130, 64, 0), 20, 1,
         **{"from": dict(point=[844, 130]), "to": dict(point=[780, 130])}, label="describes dependency"),
    card("obj_wrap", "shape", (760, 160, 120, 100), 21, 1, kind="text", text="One two three four five six seven eight"),
    card("obj_dot", "shape", (800, 275, 8, 8), 22, 1, kind="ink", points=[[4, 4]]),
    card("obj_narrow", "note", (760, 300, 120, 66), 23, 1, title="Narrow", markdown="i" * 26 + "\nSECOND"),
    card("obj_hidden", "question", (760, 420, 120, 100), 24, 1, question="Hidden?", status="answered", archived=True),
    card("obj_phantom", "arrow", (726, 470, 28, 0), 25, 1,
         **{"from": dict(object="obj_hidden"), "to": dict(object="obj_ask")}, label="answers"),
]
# The viewer's arrow constants (ARROW_*, HEAD_ZOOM, CAPTION_* in src/viewer.rs), and the line's color, as a pixel value.
HEAD_LENGTH, HEAD_ZOOM, CAPTION_ZOOM, CAPTION_SEGMENT, CAPTION_HEIGHT, CAPTION_CLEARANCE = 12, .25, .5, 48, 20, 6
STROKE_PEAK = (0x40, 0x7c)
# A tile body's rows start this far under the tile's header, and are this tall.
ROW_GAP, ROW_HEIGHT = 6, 16
# The host's arrow geometry: ArrowGap and ParallelSpacing in easld/internal/route/drawing.go, and the code tile metrics
# in codelines.go.
ARROW_GAP, PARALLEL_SPACING = 6, 20
CODE_TITLE, CODE_HEADER, CODE_CAPTION, CODE_ROW, CODE_PADDING, CODE_CONTEXT = 26, 26, 20, 16, 4, 3


def simplified(points):
    kept = []
    for point in points:
        if kept and abs(kept[-1][0] - point[0]) < .01 and abs(kept[-1][1] - point[1]) < .01:
            continue
        if len(kept) >= 2:
            (ax, ay), (bx, by) = kept[-2:]
            if abs((bx - ax) * (point[1] - by) - (by - ay) * (point[0] - bx)) < .01:
                kept[-1] = point
                continue
        kept.append(point)
    return kept * 2 if len(kept) == 1 else kept


def code_line_y(line, frame, props):
    """Where the host attaches an arrow end bound to `line` of a code tile at `frame`: `CodeLineY` in
    easld/internal/route/codelines.go, for a tile scrolled to its range whose file the host has not read, which has
    one row per line."""
    zoom = props.get("zoom", 1)
    zoom = min(max(zoom, .25), 8) if isinstance(zoom, (int, float)) and zoom > 0 else 1
    top = CODE_TITLE + CODE_HEADER + (CODE_CAPTION if props.get("caption") else 0)
    height = CODE_TITLE + max(0, frame[3] - CODE_TITLE) / zoom
    shown, scroll = max(0, height - top), 0
    if span := props.get("range"):
        first = max(0, span["start"] - 1)
        count = max(span["start"], span.get("end", span["start"])) - first
        context = max(0, min(CODE_CONTEXT, math.floor((shown - CODE_PADDING) / CODE_ROW) - count))
        scroll = max(0, first - context) * CODE_ROW
    y = min(max(top + CODE_PADDING + max(0, line - 1) * CODE_ROW - scroll + CODE_ROW / 2, top), max(top, height))
    return frame[1] + CODE_TITLE + zoom * (y - CODE_TITLE)


def clamp(value, low, high):
    return min(max(value, low), high) if low <= high else (low + high) / 2


def aim(end):
    """What the other end of an arrow aims at: a bound rectangle, a code line's row, or a point, as (x, y, w, h)."""
    kind, box, *row = end
    return box if kind == "rect" else (box[0], row[0], box[2], 0) if kind == "row" else (*box, 0, 0)


def attach(end, other, shift=(0, 0)):
    """Where a straight route leaves `end` for an end aiming at `other`, moved `shift` sideways: `attach` in
    easld/internal/route/drawing.go, for rectangles."""
    kind, box, *row = end
    if kind == "point":
        return box
    x, y, w, h = box
    if kind == "row":
        return (x + w + ARROW_GAP if other[0] + other[2] > x else x - ARROW_GAP), row[0]
    ox, oy, ow, oh = other
    sx, sy = shift
    y0, y1 = max(y, oy), min(y + h, oy + oh)
    if y0 <= y1 and (ox >= x + w or ox + ow <= x):
        return (x + w + ARROW_GAP if ox >= x + w else x - ARROW_GAP), clamp((y0 + y1) / 2 + sy, y0 + 2, y1 - 2)
    x0, x1 = max(x, ox), min(x + w, ox + ow)
    if x0 <= x1 and (oy >= y + h or oy + oh <= y):
        return clamp((x0 + x1) / 2 + sx, x0 + 2, x1 - 2), (y + h + ARROW_GAP if oy >= y + h else y - ARROW_GAP)
    cx, cy = clamp(x + w / 2 + sx, x + 2, x + w - 2), clamp(y + h / 2 + sy, y + 2, y + h - 2)
    dx, dy = ox + ow / 2 + sx - cx, oy + oh / 2 + sy - cy
    length = math.hypot(dx, dy)
    dx, dy = (dx / length, dy / length) if length > 0 else (0, -1)
    t = min((x + w - cx) / dx if dx > 0 else (x - cx) / dx if dx < 0 else math.inf,
            (y + h - cy) / dy if dy > 0 else (y - cy) / dy if dy < 0 else math.inf) + ARROW_GAP
    return cx + dx * t, cy + dy * t


def port(end, horizontal, positive, other, across=0):
    """Where an orthogonal route leaves `end` along an axis, moved `across` along its side: `sidePort` in
    easld/internal/route/drawing.go."""
    kind, box, *row = end
    if kind == "point":
        return box
    x, y, w, h = box
    if kind == "row":
        return (x + w + ARROW_GAP if positive else x - ARROW_GAP), row[0]
    if horizontal:
        low, high = max(y, other[1]), min(y + h, other[1] + other[3])
        shared = (low + high) / 2 if low <= high else y + h / 2
        return (x + w + ARROW_GAP if positive else x - ARROW_GAP), clamp(shared + across, y + 4, y + h - 4)
    low, high = max(x, other[0]), min(x + w, other[0] + other[2])
    shared = (low + high) / 2 if low <= high else x + w / 2
    return clamp(shared + across, x + 4, x + w - 4), (y + h + ARROW_GAP if positive else y - ARROW_GAP)


def parallel_offsets(arrows):
    """How far left of its way the host draws each of the `arrows`, by ID, that shares its two objects with another:
    `ParallelOffsets` in easld/internal/route/drawing.go. `avoid` arrows and arrows with a free end have none."""
    pairs = {}
    for id, props in sorted(arrows.items()):
        ends = [props.get(end, {}).get("object") for end in ("from", "to")]
        if props.get("route") != "avoid" and None not in ends and ends[0] != ends[1]:
            pairs.setdefault(tuple(sorted(ends)), []).append((id, ends[0] < ends[1]))
    offsets = {}
    for members in pairs.values():
        for rank, (id, forward) in enumerate(members if len(members) > 1 else []):
            shift = (rank - (len(members) - 1) / 2) * PARALLEL_SPACING
            offsets[id] = shift if forward else -shift
    return offsets


def host_route(start, end, style, offset=0):
    """The route the host draws between two ends, each ("point", (x, y)), ("rect", frame), or ("row", frame, y),
    `offset` left of its way when it shares its two objects with other arrows: `Path` and `orthogonal` in
    easld/internal/route/drawing.go, for arrows with nothing in the way of an `avoid` one."""
    a, b = (end[1] if end[0] != "point" else aim(end) for end in (start, end))
    gap_x, gap_y = max(b[0] - a[0] - a[2], a[0] - b[0] - b[2]), max(b[1] - a[1] - a[3], a[1] - b[1] - b[3])
    if style == "straight" or not (gap_x > 0 or gap_y > 0):
        (ax, ay, aw, ah), (bx, by, bw, bh) = aim(start), aim(end)
        dx, dy = bx + bw / 2 - ax - aw / 2, by + bh / 2 - ay - ah / 2
        length = math.hypot(dx, dy)
        shift = (dy / length * offset, -dx / length * offset) if offset and length > 0 else (0, 0)
        return [attach(start, aim(end), shift), attach(end, aim(start), shift)]
    rows = "row" in (start[0], end[0])
    if rows and gap_x <= 0:
        tail, tip = port(start, True, True, aim(end), -offset), port(end, True, True, aim(start), -offset)
        x = max(a[0] + a[2], b[0] + b[2]) + ARROW_GAP + 24 + offset
        return simplified([tail, (x, tail[1]), (x, tip[1]), tip])
    horizontal = rows or gap_x >= gap_y
    axis = 0 if horizontal else 1
    forward = b[axis] + b[axis + 2] / 2 >= a[axis] + a[axis + 2] / 2
    # An offset is square to the way the route runs: up, along a run that heads right.
    across = -offset if horizontal == forward else offset
    tail = port(start, horizontal, forward, aim(end), across)
    tip = port(end, horizontal, not forward, aim(start), across)
    if horizontal:
        jog = (tail[0] + tip[0]) / 2 - across
        return simplified([tail, (jog, tail[1]), (jog, tip[1]), tip])
    jog = (tail[1] + tip[1]) / 2 - across
    return simplified([tail, (tail[0], jog), (tip[0], jog), tip])


def require_bounds(id, route, frame):
    """The host bounds each arrow by the route it drew, so `board.get` confirms the ends and turns placed here."""
    xs, ys = [x for x, _ in route], [y for _, y in route]
    x, y, w, h = frame
    require(max(abs(min(xs) - x), abs(min(ys) - y), abs(max(xs) - x - w), abs(max(ys) - y - h)) < .05,
            f"{id}: the host bounds its route by {frame}, not the route {route} placed here")


def chip_box(points, caption):
    """Where the viewer draws the caption chip of an arrow whose route is on screen at `points`, as (left, top, right,
    bottom), or None without a segment CAPTION_SEGMENT px long. As on the host, a chip on the middle of the longest
    segment stays 12 px clear of the head's tip and 6 px clear of the tail; else it sits CAPTION_CLEARANCE px beside
    that segment, above it or right of an upright one."""
    longest = None
    for a, b in zip(points, points[1:]):
        if math.dist(a, b) >= CAPTION_SEGMENT and (longest is None or math.dist(a, b) >= math.dist(*longest)):
            longest = a, b
    if longest is None:
        return None
    (ax, ay), (bx, by) = longest
    w, h, length = min(len(caption) * 6.6 + 18, 240), CAPTION_HEIGHT, math.dist(*longest)
    mx, my = (ax + bx) / 2, (ay + by) / 2
    near = lambda point, margin: abs(mx - point[0]) < w / 2 + margin and abs(my - point[1]) < h / 2 + margin
    if near(points[-1], 12) or near(points[0], 6):
        nx, ny = (1, 0) if abs(bx - ax) < .5 else ((ay - by) / length, (bx - ax) / length)
        nx, ny = (-nx, -ny) if ny > 0 else (nx, ny)
        lift = abs(nx) * w / 2 + abs(ny) * h / 2 + CAPTION_CLEARANCE
        mx, my = mx + nx * lift, my + ny * lift
    return mx - w / 2, my - h / 2, mx + w / 2, my + h / 2


def peak(image, point, radius=2):
    """The brightest channel value in the square of pixels `radius` around screen `point`."""
    x, y = math.floor(point[0]), math.floor(point[1])
    return max(max(pixel) for pixel in image.crop((x - radius, y - radius, x + radius + 1, y + radius + 1)).getdata())


def tinted(image, box):
    """How many pixels in `box` have channels more than 1 apart, which no neutral gray, or antialiased edge of one,
    has."""
    red, green, blue = image.crop(box).split()
    spread = ImageChops.subtract(ImageChops.lighter(ImageChops.lighter(red, green), blue),
                                 ImageChops.darker(ImageChops.darker(red, green), blue))
    return spread.point(lambda value: 255 if value > 1 else 0).histogram()[255]


def body_slots(crop, scale=1):
    """The rows of body text in `crop`, which starts under a tile's header and ends inside its edge, as the set of
    ROW_HEIGHT-tall rows with ink in them, and the ink that falls in the gap above the first row, at display `scale`."""
    rows = [row for row in range(crop.height)
            if any(not match(crop.getpixel((col, row)), "body") for col in range(crop.width))]
    gap, height = ROW_GAP * scale, ROW_HEIGHT * scale
    return {int((row - gap) // height) for row in rows if row >= gap}, [row for row in rows if row < gap]


def corner_bleed(image, frame, radius=8):
    """The device pixels of a card's four corners, at scale 1, that lie more than 1.2 px outside its rounded corner
    and are not the backdrop."""
    left, top, right, bottom = frame
    bleed = []
    for i in range(left - 1, right + 1):
        for j in range(top - 1, bottom + 1):
            cx, cy = i + .5, j + .5
            dx, dy = radius - min(cx - left, right - cx, radius), radius - min(cy - top, bottom - cy, radius)
            if math.hypot(dx, dy) > radius + 1.2 and not match(image.getpixel((i, j)), "background"):
                bleed.append((i, j))
    return bleed


def prove_fidelity(box, display, viewer, endpoint, receipt):
    """Routed arrows, real shapes, and multi-line tile bodies, at 100%, 50%, and 25%: each arrow's line, head, and
    caption lie where its bindings put them, a caption never hides its arrow's head, a shape is its own geometry and
    not its bounds, a text shape wraps, a one-point stroke is a dot, each tile shows whole rows of body text inside
    its edge, nothing reaches past a rounded corner, nothing is tinted, an arrow to an archived question draws nothing,
    and the detail that does not fit a zoom is left out."""
    root = box.scratch / "fidelity"
    root.mkdir()
    board = seed(box.home, root, FIDELITY_CARDS)
    require(rpc(endpoint, "board.open", root=str(root)) ==
            dict(board=board, root=str(root), objects=len(FIDELITY_CARDS)), "fidelity board did not open")
    objects = rpc(endpoint, "board.get", board=board)["objects"]
    frames = {o["id"]: tuple(o["frame"][key] for key in "xywh") for o in objects}
    props = {o["id"]: o["props"] for o in objects}
    kinds = {o["id"]: o["type"] for o in objects}
    layout = PerfBoard(objects)
    stats = receipt["viewers"]["fidelity"] = {"expected_failures": 0}

    def end_of(binding):
        """What an arrow end binds, as `host_route` takes it, or None for an archived question, which the host hides."""
        if "point" in binding:
            return "point", tuple(binding["point"])
        id = binding["object"]
        if kinds[id] == "question" and props[id].get("archived"):
            return None
        if kinds[id] == "code" and "lines" in binding:
            return "row", frames[id], code_line_y(binding["lines"]["start"], frames[id], props[id])
        return "rect", frames[id]

    routes, hidden = {}, []
    offsets = parallel_offsets({id: p for id, p in props.items() if kinds[id] == "arrow"})
    for id, p in props.items():
        if kinds[id] != "arrow":
            continue
        ends = end_of(p["from"]), end_of(p["to"])
        if None in ends:
            hidden.append(id)
            continue
        routes[id] = host_route(*ends, p.get("route", "straight"), offsets.get(id, 0))
        require_bounds(id, routes[id], frames[id])
    captions = {id: props[id].get("label", props[id].get("relation")) for id in routes}
    require(routes["obj_reads"][0][1] == routes["obj_reads"][-1][1] and len(routes["obj_asks"]) == 4 and
            len(routes["obj_feeds"]) == 2 and hidden == ["obj_phantom"],
            f"the host routed the fidelity arrows unexpectedly: {routes}, hidden {hidden}")
    # The free point is the tail, above the line it points to, which lies below the code tile's middle, on its left
    # edge.
    require(routes["obj_line"] == [(-24, 322), (-6, 376)], f"the line arrow's route is {routes['obj_line']}")
    receipt["fidelity"] = dict(routes=routes, hidden=hidden)

    def check_at(camera):
        zoom, dx, dy = camera
        problems, seen = [], {}

        def screen(point):
            return point[0] * zoom + dx, point[1] * zoom + dy

        def tile(id):
            x, y, w, h = (round(v) for v in (frames[id][0] * zoom + dx, frames[id][1] * zoom + dy,
                                             frames[id][2] * zoom, frames[id][3] * zoom))
            return x, y, w, h

        def check(image):
            problems.clear()
            canvas = (0, 0, window.width, window.canvas_height)
            if count := tinted(image, canvas):
                problems.append(f"{count} canvas pixels are tinted")

            def on_line(label, point, present=True, radius=2):
                value = peak(image, point, radius)
                lit = STROKE_PEAK[0] <= value <= STROKE_PEAK[1]
                if present and not lit:
                    problems.append(f"{label}: expected the line near {tuple(round(v, 1) for v in point)}, peak {value}")
                if not present and value > 0x0c:
                    problems.append(f"{label}: expected backdrop near {tuple(round(v, 1) for v in point)}, peak {value}")

            def toward(a, b):
                """The unit direction from `a` to `b`, and the distance."""
                length = math.hypot(b[0] - a[0], b[1] - a[1])
                return (b[0] - a[0]) / length, (b[1] - a[1]) / length, length

            for id, path in routes.items():
                points = [screen(point) for point in path]
                segments = list(zip(points, points[1:]))
                chip = chip_box(points, captions[id]) if captions[id] and zoom >= CAPTION_ZOOM else None

                def under_chip(point, pad):
                    return chip is not None and (chip[0] - pad <= point[0] <= chip[2] + pad and
                                                 chip[1] - pad <= point[1] <= chip[3] + pad)

                def clear(label, point, radius=1):
                    """Backdrop near `point`, unless the chip is there."""
                    if not under_chip(point, radius + 2):
                        on_line(label, point, False, radius)

                for index, (a, b) in enumerate(segments):
                    ux, uy, length = toward(a, b)
                    if length < 14:
                        continue
                    # Off the line it is backdrop: the line is 1.5 px wide, not a ribbon or a box.
                    for t in (.25, .75):
                        point = a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t
                        if not under_chip(point, 2):
                            on_line(f"{id} segment {index}", point)
                        clear(f"{id} beside segment {index}", (point[0] - uy * 9, point[1] + ux * 9))
                # The head: filled just behind the tip, and as wide as 12 px of it is, from 25%, wherever the chip is.
                (ax, ay), (tx, ty) = points[-2:]
                ux, uy, length = toward((ax, ay), (tx, ty))
                reach = min(HEAD_LENGTH, length)
                back = lambda d, s=0: (tx - ux * d - uy * s, ty - uy * d + ux * s)
                for s in (-2.2, 0, 2.2):
                    on_line(f"{id} head", back(reach * .66, s), radius=0)
                clear(f"{id} beside head", back(reach * .66, reach * .45 + 4))
                clear(f"{id} behind head", back(reach + 6, 7))
                # No head at the tail, on a route long enough that the head does not reach back there.
                (sx, sy), (bx, by) = points[:2]
                sx_, sy_, first = toward((sx, sy), (bx, by))
                if len(segments) > 1 or first >= HEAD_LENGTH + 12:
                    clear(f"{id} tail", (sx + sx_ * 7 - sy_ * 4.5, sy + sy_ * 7 + sx_ * 4.5))
                # The caption's chip, on the longest segment or beside it, and not there without room or zoom.
                if captions[id]:
                    longest = max(segments, key=lambda s: math.dist(*s))
                    cx, cy = (((chip[0] + chip[2]) / 2, (chip[1] + chip[3]) / 2) if chip else
                              ((longest[0][0] + longest[1][0]) / 2, (longest[0][1] + longest[1][1]) / 2))
                    ink = bright_pixels(image, (round(cx) - 22, round(cy) - 6, round(cx) + 22, round(cy) + 6))
                    if chip:
                        if ink < 6:
                            problems.append(f"{id}: the caption {captions[id]!r} shows {ink} bright pixels")
                        # Above and below the text, the chip is its body color or its hairline edge, with no line
                        # through it.
                        for above in (-8, 8):
                            pixel = image.getpixel((round(cx), round(cy) + above))
                            if not (match(pixel, "body") or match(pixel, "edge")):
                                problems.append(f"{id}: the chip is {pixel} {above} px from its middle")
                    elif ink:
                        problems.append(f"{id}: a caption shows at {zoom:g}x, {ink} bright pixels")
                    seen[f"{id} caption"] = dict(chip=chip and [round(v, 1) for v in chip], bright=ink)

            # The two short arrows that point opposite ways, with the same caption, do not look the same.
            def around(id):
                x, y, w, _ = tile(id)
                return image.crop((x - 20, y - 30, x + w + 20, y + 10))
            if not ImageChops.difference(around("obj_toward"), around("obj_away")).getbbox():
                problems.append("the short arrows pointing opposite ways look the same")
            # An arrow bound to an archived question draws nothing: neither its line nor its caption.
            for id in hidden:
                x, y, w, h = tile(id)
                reach = max(2, round(14 * zoom))
                if (value := max(max(pixel) for pixel in image.crop((x + 1, y - reach, x + w - 1, y + h + reach))
                                 .getdata())) > 0x0c:
                    problems.append(f"{id}: an arrow to an archived question paints {value} near its frame")

            # Shapes are their own geometry. A rectangle is its bounds; an ellipse touches them only where it is
            # widest; text shows no outline; ink is its stroke.
            detail = zoom >= CAPTION_ZOOM
            x, y, w, h = tile("obj_box")
            for label, point, color in (("rectangle interior", (x + 6, y + 6), "panel"),
                                        ("rectangle edge", (x + 1, y + h / 2), "outline")):
                if not any(match(image.getpixel((round(point[0]) + d, round(point[1]))), color) for d in (-1, 0, 1)):
                    problems.append(f"{label} is not {color}")
            ink = bright_pixels(image, (x + 8, y + 4, x + w - 8, y + h - 4))
            if (ink < 8) if detail else ink:
                problems.append(f"rectangle label shows {ink} bright pixels at {zoom:g}x")
            x, y, w, h = tile("obj_oval")
            for label, point, color in (("ellipse corner", (x + 3, y + 3), "background"),
                                        ("ellipse far corner", (x + w - 4, y + h - 4), "background"),
                                        ("ellipse interior", (x + w * .1, y + h / 2), "body")):
                if not match(image.getpixel((round(point[0]), round(point[1]))), color):
                    problems.append(f"{label} at {tuple(round(v) for v in point)} is "
                                    f"{image.getpixel((round(point[0]), round(point[1])))}, not {color}")
            for label, point in (("ellipse top", (x + w / 2, y + .5)), ("ellipse left", (x + .5, y + h / 2)),
                                 ("ellipse bottom", (x + w / 2, y + h - .5))):
                on_line(label, point, True, 2)
            ink = bright_pixels(image, (x + w // 4, y + h // 4, x + w - w // 4, y + h - h // 4))
            if (ink < 8) if detail else ink:
                problems.append(f"ellipse label shows {ink} bright pixels at {zoom:g}x")
            x, y, w, h = tile("obj_words")
            ink = bright_pixels(image, (x, y, x + w, y + h))
            # A text shape's size scales with the board: 20 px at 100%, shown from 8 px.
            if (ink < 12) if zoom >= .4 else ink:
                problems.append(f"text shape shows {ink} bright pixels at {zoom:g}x")
            for label, row in (("top", y - 1), ("bottom", y + h)):
                if any(not match(image.getpixel((col, row)), "background") for col in range(x, x + w)):
                    problems.append(f"text shape has an outline on its {label}")
            x, y, w, h = frames["obj_scribble"]
            for px, py in ((40, 10), (80, 70), (120, 10)):
                on_line(f"ink vertex {px},{py}", screen((x + px, y + py)), True, 2)
            for label, point in (("ink box top", screen((x + w / 2, y + 1))), ("ink box left", screen((x + 1, y + h / 2)))):
                on_line(label, point, False, 0)
            # A one-point stroke is a dot, as on the host, and no wider than one.
            x, y, _, _ = frames["obj_dot"]
            dot = screen((x + 4, y + 4))
            on_line("ink dot", dot, True, 1)
            on_line("beside the ink dot", (dot[0] + 6, dot[1]), False, 1)
            # A text shape wraps at its frame's width: each of its first lines shows text, and none shows below it.
            # Below an 8 px font it shows nothing.
            x, y, w, h = tile("obj_wrap")
            line = 24 * zoom
            bands = [bright_pixels(image, (x, round(y + line * n), x + w, round(y + line * (n + 1))))
                     for n in range(int(h // line))]
            spill = bright_pixels(image, (x, y + h, x + w, y + h + round(line)))
            lines, least = (3, 12) if zoom == 1 else (2, 4) if zoom >= .4 else (0, 0)
            if min(bands[:lines], default=least) < least or (not lines and sum(bands)) or spill:
                problems.append(f"the wrapping text shape shows {bands} bright pixels a line and {spill} below it")
            seen["obj_wrap"] = dict(bands=bands, below=spill)

            # Body rows: whole rows, inside the side padding, with nothing past a rounded corner. A narrow first line
            # takes one row, and leaves the second row to the next line. A tile without its title, under 50% or
            # 64 px wide, as `titled` in src/viewer.rs has it, is plain.
            for id, lines in (("obj_left", 5), ("obj_right", 99), ("obj_code", 3), ("obj_ask", 2), ("obj_narrow", 2)):
                x, y, w, h = tile(id)
                if not detail or w < 64:
                    if not all(match(image.getpixel((i, j)), "body") for i in range(x + 10, x + w - 10)
                               for j in range(y + 2, y + h - 2)):
                        problems.append(f"{id}: a tile at {zoom:g}x is not plain")
                    continue
                rows = max(1, (h - 34) // ROW_HEIGHT)
                filled, gap = body_slots(image.crop((x + 9, y + 1 + 26, x + w - 9, y + h - 1)))
                if filled != set(range(min(lines, rows))) or gap:
                    problems.append(f"{id}: body rows {sorted(filled)} with ink in the gap at {gap}, not the first "
                                    f"{min(lines, rows)} of {rows} rows")
                for side, strip in (("left", (x + 1, y + 27, x + 8, y + h - 9)),
                                    ("right", (x + w - 8, y + 27, x + w - 1, y + h - 9))):
                    if any(not match(pixel, "body") for pixel in image.crop(strip).getdata()):
                        problems.append(f"{id}: text reaches the {side} padding")
                if bleed := corner_bleed(image, (x, y, x + w, y + h)):
                    problems.append(f"{id}: {len(bleed)} pixels past a rounded corner, such as {bleed[:3]}")
                seen[id] = dict(rows=rows, filled=sorted(filled))
            require(not problems, f"{zoom:g}x: " + "; ".join(problems))
            return dict(zoom=zoom, seen=seen)

        return check

    started = time.monotonic()
    with box.child("fidelity", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
        window = Window(box, display, proc)
        camera = layout.fit(window)
        require(camera[0] == 1, f"the fidelity board does not fit at 100%: {camera}")
        frame(window, receipt, "23a-fidelity-100", check_at(camera), started)
        for name, key in (("23b-fidelity-50", "3"), ("23c-fidelity-25", "2")):
            started = time.monotonic()
            window.xdo("key", key)
            camera = layout.after(window, camera, key)
            frame(window, receipt, name, check_at(camera), started)
        window.quit()
        loads, failures = status(log, stats)
        require(len(loads) == 1 and not failures and f"board={board} revision={REVISION} objects="
                f"{len(FIDELITY_CARDS)} " in loads[0], "fidelity snapshot identity")


# Routes past what a jog shows, and shapes too small for what they hold, on a board that fits at 100%. A wall between
# From and To sends their `avoid` arrow over it, into To's top. Two `orthogonal` arrows between A and B draw apart,
# and the offset takes one's jog past its head. A text shape 5 px tall is too short for a line of its text, beside
# one a line tall. A one-point stroke in a 2 × 2 frame sits beside one in an 8 × 8 frame. A note of only a fence and
# blank lines sits beside one that says `note`.
ROUTE_CARDS = [
    card("obj_from", "note", (40, 60, 100, 100), 1, 1, title="From", markdown="a"),
    card("obj_wall", "note", (280, 20, 52, 200), 2, 1, title="Wall", markdown="b"),
    card("obj_to", "note", (340, 60, 100, 100), 3, 1, title="To", markdown="c"),
    card("obj_pa", "note", (500, 60, 100, 100), 4, 1, title="A", markdown="d"),
    card("obj_pb", "note", (619, 168, 100, 100), 5, 1, title="B", markdown="e"),
    card("obj_over", "arrow", (146, 2, 244, 108), 10, 1,
         **{"from": dict(object="obj_from"), "to": dict(object="obj_to")}, route="avoid"),
    card("obj_pair1", "arrow", (599.5, 120, 13.5, 108), 11, 1,
         **{"from": dict(object="obj_pa"), "to": dict(object="obj_pb")}, route="orthogonal"),
    card("obj_pair2", "arrow", (606, 100, 13.5, 108), 12, 1,
         **{"from": dict(object="obj_pa"), "to": dict(object="obj_pb")}, route="orthogonal"),
    card("obj_short", "shape", (40, 330, 120, 5), 20, 1, kind="text", text="HIDDEN"),
    card("obj_tall", "shape", (200, 330, 120, 24), 21, 1, kind="text", text="HIDDEN"),
    card("obj_speck", "shape", (40, 420, 2, 2), 22, 1, kind="ink", points=[[1, 1]]),
    card("obj_spot", "shape", (200, 420, 8, 8), 23, 1, kind="ink", points=[[4, 4]]),
    card("obj_blank", "note", (360, 300, 140, 100), 24, 1, title="Blank", markdown="```\n\n\n```"),
    card("obj_word", "note", (540, 300, 140, 100), 25, 1, title="Word", markdown="note"),
]
# The route easld's search draws for obj_over: out of From's right side, up the middle of the channel left of the
# wall, over the wall's top, 18 px clear of it, and down into To's top. The tip at (390, 54) is where its bindings and
# the wall put it, not To's left side, which faces From.
AVOID_OVER = [(146, 110), (210, 110), (210, 2), (390, 2), (390, 54)]


def prove_routes(box, display, viewer, endpoint, receipt):
    """At 100%, an `avoid` arrow ends where the host's search ends it, over a tile in its way, and two orthogonal arrows
    between the same two tiles each end at their own ports, though one's jog runs past its head. A text shape too
    short for a line of its text shows none, in its frame or below it, and a one-point stroke in a 2 × 2 frame is the
    same dot, pixel for pixel, as one in an 8 × 8 frame. A note of only a fence and blank lines draws nothing under its
    header, where one that says `note` draws the word."""
    root = box.scratch / "routes"
    root.mkdir()
    board = seed(box.home, root, ROUTE_CARDS)
    require(rpc(endpoint, "board.open", root=str(root)) ==
            dict(board=board, root=str(root), objects=len(ROUTE_CARDS)), "route board did not open")
    objects = rpc(endpoint, "board.get", board=board)["objects"]
    frames = {o["id"]: tuple(o["frame"][key] for key in "xywh") for o in objects}
    arrows = {o["id"]: o["props"] for o in objects if o["type"] == "arrow"}
    offsets = parallel_offsets(arrows)
    require(offsets == {"obj_pair1": -PARALLEL_SPACING / 2, "obj_pair2": PARALLEL_SPACING / 2},
            f"the pair's offsets are {offsets}")
    routes = {id: host_route(*(("rect", frames[p[end]["object"]]) for end in ("from", "to")), p["route"], offsets[id])
              for id, p in arrows.items() if p["route"] != "avoid"}
    routes["obj_over"] = AVOID_OVER
    for id, route in routes.items():
        require_bounds(id, route, frames[id])
    # The jog runs past the head, so the head is not at a corner of the arrow's bounds.
    x, _, w, _ = frames["obj_pair2"]
    require(routes["obj_pair2"][-1][0] < x + w, f"obj_pair2's head is at its bounds: {routes['obj_pair2']}")
    receipt["routes"] = dict(routes=routes, offsets=offsets)
    layout = PerfBoard(objects)
    stats = receipt["viewers"]["routes"] = {"expected_failures": 0}

    def check_at(camera):
        zoom, dx, dy = camera

        def screen(point):
            return point[0] * zoom + dx, point[1] * zoom + dy

        def tile(id):
            return tuple(round(v) for v in (*screen(frames[id][:2]), frames[id][2] * zoom, frames[id][3] * zoom))

        def check(image):
            problems = []

            def near(point):
                return tuple(round(v, 1) for v in point)

            def lit(label, point, radius=1):
                if not STROKE_PEAK[0] <= (value := peak(image, point, radius)) <= STROKE_PEAK[1]:
                    problems.append(f"{label}: expected the line near {near(point)}, peak {value}")

            def bare(label, point):
                if (value := peak(image, point, 1)) > 0x0c:
                    problems.append(f"{label}: expected backdrop near {near(point)}, peak {value}")

            # Every segment is where the host draws it, a head's too: a 6.5 px last segment is all head.
            for id, path in routes.items():
                points = [screen(point) for point in path]
                for index, (a, b) in enumerate(zip(points, points[1:])):
                    length = math.dist(a, b)
                    for t in (.25, .5, .75) if length >= 24 else (.5,) if length >= 4 else ():
                        lit(f"{id} segment {index}", (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t))
            # The avoid arrow's head points down into To's top, and nothing runs straight from From toward To's left
            # side, through the wall.
            tx, ty = screen(AVOID_OVER[-1])
            for s in (-2.2, 0, 2.2):
                lit("obj_over head", (tx + s, ty - HEAD_LENGTH * .66), radius=0)
            for x in (240, 265):
                bare("between From and the wall", screen((x, 110)))
            # No text in or below a text shape too short for a line of it, beside one that shows its line.
            x, y, w, h = tile("obj_short")
            hidden = bright_pixels(image, (x, y, x + w, y + h + 24))
            x, y, w, h = tile("obj_tall")
            shown = bright_pixels(image, (x, y, x + w, y + h))
            if hidden or shown < 12:
                problems.append(f"the 5 px text shape shows {hidden} bright pixels and the 24 px one {shown}")
            # The dot in a 2 × 2 frame is the dot in an 8 × 8 one, not a square outline.
            speck, spot = (image.crop((cx - 5, cy - 5, cx + 6, cy + 6)) for cx, cy in (
                map(math.floor, screen(point)) for point in ((41, 421), (204, 424))))
            if ImageChops.difference(speck, spot).getbbox() or peak(spot, (5, 5), 2) < STROKE_PEAK[0]:
                problems.append(f"the 2 × 2 stroke {list(speck.getdata())} is not the 8 × 8 one's dot "
                                f"{list(spot.getdata())}")
            # Under its header, a note of a fence and blank lines draws no text, not even its kind's name.
            bodies = {}
            for id in ("obj_blank", "obj_word"):
                x, y, w, h = tile(id)
                bodies[id] = bright_pixels(image, (x + 4, y + TILE_HEADER + 2, x + w - 4, y + h - 4))
            if bodies["obj_blank"] or bodies["obj_word"] < 12:
                problems.append(f"under their headers, the blank note shows {bodies['obj_blank']} bright pixels and "
                                f"the one that says `note` {bodies['obj_word']}")
            require(not problems, f"{zoom:g}x: " + "; ".join(problems))
            return dict(zoom=zoom, text_bright_pixels=dict(short=hidden, tall=shown),
                        body_bright_pixels=dict(blank=bodies["obj_blank"], word=bodies["obj_word"]))

        return check

    started = time.monotonic()
    with box.child("routes", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
        window = Window(box, display, proc)
        camera = layout.fit(window)
        require(camera[0] == 1, f"the route board does not fit at 100%: {camera}")
        frame(window, receipt, "23d-routes-100", check_at(camera), started)
        window.quit()
        loads, failures = status(log, stats)
        require(len(loads) == 1 and not failures and f"board={board} revision={REVISION} objects="
                f"{len(ROUTE_CARDS)} " in loads[0], "route snapshot identity")


# At 100%, two strokes in the 128 px tile of ink from x = 384 to 512, centered at x = 0: one in the viewport, and one
# past its right edge until a pan of 64 px shows it. Two rectangles fit the board at 50%.
INK_PAN_CARDS = [
    card("obj_left", "shape", (-900, -100, 10, 200), 1, 1, kind="rect"),
    card("obj_right", "shape", (890, -100, 10, 200), 2, 1, kind="rect"),
    card("obj_shown", "shape", (450, -2, 12, 4), 3, 1, kind="ink", points=[[0, 2], [12, 2]]),
    card("obj_exposed", "shape", (497, -2, 10, 4), 4, 1, kind="ink", points=[[0, 2], [10, 2]]),
]


def ink_stack(x, strokes, z):
    """`strokes` strokes across the bodies of notes at `x`, each over a note but the first, which is over none."""
    cards = []
    for index in range(strokes):
        if index:
            cards.append(card(f"obj_note_{x}_{index}", "note", (x, 0, 200, 100), z, 1, title="Note"))
            z += 1
        cards.append(card(f"obj_ink_{x}_{index}", "shape", (x, 0, 200, 100), z, 1, kind="ink",
                          points=[[10, 70], [190, 70]]))
        z += 1
    return cards


# Strokes and notes in turn, five strokes and then six, each on the note before it. The board fits at 100%.
INK_STACK_CARDS = ink_stack(0, 5, 1) + ink_stack(260, 6, 20)


def prove_ink(box, display, viewer, endpoint, receipt):
    """At 100%, a tile of ink holds all the ink that reaches it, so a pan of 64 px shows a stroke that was past the
    viewport in a tile that showed already, beside the stroke that showed before. And each stroke paints where it is
    among the board's objects, so the fifth and the sixth of strokes that each lie over a note show over it."""
    for name, cards in (("ink-pan", INK_PAN_CARDS), ("ink-stacks", INK_STACK_CARDS)):
        root = box.scratch / name
        root.mkdir()
        board = seed(box.home, root, cards)
        require(rpc(endpoint, "board.open", root=str(root)) == dict(board=board, root=str(root), objects=len(cards)),
                f"{name} board did not open")
        layout = PerfBoard(rpc(endpoint, "board.get", board=board)["objects"])
        stats = receipt["viewers"][name] = {"expected_failures": 0}

        def lit(camera, points, under=()):
            zoom, dx, dy = camera

            def check(image):
                peaks = {label: peak(image, (x * zoom + dx, y * zoom + dy), 1) for label, (x, y) in points.items()}
                below = {label: peak(image, (x * zoom + dx, y * zoom + dy), 1) for label, (x, y) in under}
                dark = {label: value for label, value in peaks.items()
                        if not STROKE_PEAK[0] <= value <= STROKE_PEAK[1]}
                require(not dark and all(value < STROKE_PEAK[0] for value in below.values()),
                        f"expected ink at {points} and none at {dict(under)}: peaks {peaks}, beside {below}")
                return dict(camera=camera, peaks=peaks, beside=below)

            return check

        started = time.monotonic()
        with box.child(name, viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
            window = Window(box, display, proc)
            camera = layout.fit(window)
            if name == "ink-pan":
                frame(window, receipt, "24a-ink-pan-fit", lit(camera, {"obj_shown": (456, 0)}), started)
                started = time.monotonic()
                window.xdo("key", "4")
                camera = layout.after(window, camera, "4")
                require(camera == (1, 480, 308), f"the ink board is not centered at 100%: {camera}")
                frame(window, receipt, "24b-ink-pan-100", lit(camera, {"obj_shown": (456, 0)}), started)
                started = time.monotonic()
                window.xdo("key", "Right")
                camera = layout.after(window, camera, (-64, 0))
                frame(window, receipt, "24c-ink-pan-right",
                      lit(camera, {"obj_shown": (456, 0), "obj_exposed": (502, 0)}), started)
            else:
                require(camera[0] == 1, f"the ink stacks do not fit at 100%: {camera}")
                strokes = {"fifth stroke": (100, 70), "sixth stroke": (360, 70)}
                notes = [("fifth's note", (100, 82)), ("sixth's note", (360, 82))]
                frame(window, receipt, "24d-ink-stacks", lit(camera, strokes, notes), started)
            window.quit()
            loads, failures = status(log, stats)
            require(len(loads) == 1 and not failures and f"board={board} revision={REVISION} objects={len(cards)} "
                    in loads[0], f"{name} snapshot identity")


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

    def start(self, box, stack):
        """Listen at `path`, and relay on a new thread that `stack` stops when it closes, or else `box` when it ends."""
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(self.path))
        self.path.chmod(0o600)
        self.listener.listen()
        self.listener.settimeout(0.1)
        self.thread = threading.Thread(target=self.serve)
        # A signal waits until the thread is on `stack` and `box`, so that the proof never waits at exit for a thread
        # that nothing stops.
        with interrupts:
            self.thread.start()
            box.wires.append(self)
            stack.push(self)
        return self

    def close(self):
        """Stop the thread, which takes at most about 1 s, and close the listener. Closing again does nothing."""
        # A signal waits until both are done.
        with interrupts:
            self.stop.set()
            self.thread.join(timeout=4)
            self.listener.close()

    def __exit__(self, exc_type, _exc, _traceback):
        self.close()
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
    with ExitStack() as stack:
        wire = LiveWire(proxy, endpoint).start(box, stack)
        proc, log = stack.enter_context(box.child("live", viewer, "--socket", proxy, "--board", board, env=display))
        window = Window(box, display, proc)

        def show(name, current, tile_y=None, selected=False, gaps=(), stale=False,
                 pan=(-64, 0), zoom=1, screen_pan=(0, 0)):
            def check(image):
                offset_x, offset_y = 68 + pan[0], 22 + pan[1]
                points = [((220, 260), "body"), ((736, 420), "background")]
                if zoom == 1:
                    points.extend([((727, 420), "outline"), ((728, 420), "background")])
                points.extend(((x + width // 2, y + height // 2), "background") for y in gaps)
                if tile_y is not None:
                    mid_x, mid_y = x + width // 2, tile_y + height // 2
                    step = 1 if zoom == 1 else 4
                    # At 100% the border samples land on the tile's 1 px edge, and at 50% inside it.
                    border = "selected" if selected else "edge" if step == 1 else "body"
                    points.extend([
                        ((x - step, mid_y), "background"), ((x + step - 1, mid_y), border),
                        ((mid_x, tile_y + height - 12), "body"), ((x + width - step, mid_y), border),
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


def prove(box, viewer, easld, receipt, save):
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
        # Room for the window at the largest of DEVICE_SCALES.
        display = box.x11(stack, screen=(round(960 * max(DEVICE_SCALES)), round(660 * max(DEVICE_SCALES))))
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
        prove_preview_cutoff(box, display, viewer, endpoint, receipt)
        prove_fidelity(box, display, viewer, endpoint, receipt)
        prove_routes(box, display, viewer, endpoint, receipt)
        prove_ink(box, display, viewer, endpoint, receipt)
        prove_device_pixels(box, display, viewer, endpoint, receipt)
        prove_live(box, display, viewer, easld, endpoint, daemon, manifest, receipt)
        prove_capture(box, display, viewer, endpoint, manifest, receipt)
        require(not any((box.home / "zmx").glob("*")), "live replay created terminal session files")


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def pins():
    import tomllib

    desktop = Path(__file__).resolve().parents[1]
    cargo = tomllib.loads((desktop / "Cargo.toml").read_text())
    toolchain = tomllib.loads((desktop / "rust-toolchain.toml").read_text())
    return dict(gpui=cargo["dependencies"]["gpui"]["rev"], rust=toolchain["toolchain"]["channel"])


def capture_set(box, viewer, easld, out):
    result = dict(schema_version=1, api_version=2, dpi=DPI, scale=1,
                  backend="x11/xvfb/lavapipe", pins=pins(),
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
        wire = LiveWire(proxy, endpoint).start(box, stack)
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
                    # The selection ring is 2 px wide. Its inner pixel is the body otherwise; its outer one can be
                    # an unselected tile's hairline.
                    require((pixel(right - 2 * step, mid_y) != body) == selected,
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


# The display scales of the device-pixel replay: whole ones, and fractional ones, at which GPUI rounds each edge of a
# rectangle and each stroke width to whole device pixels separately.
DEVICE_SCALES = (1, 1.25, 1.5, 2)
# The least height at which a titled tile paints its own surface, as in src/viewer.rs: its 1 px edge, its header, and a
# whole 8 px corner below the header.
PAINTED_HEIGHT = 1 + TILE_HEADER + 8
# Titled tiles whose edges land on every phase of the device pixel grid at 125% and 150%: each starts 1 px further right
# and down than a multiple of 4, and is 1 px wider and taller than the last. A shape shows GPUI's own 1 px border, an
# arrow its route, and the ask's context chips select a tile, the shape, and the arrow. Two tiles at the same phase of
# the grid are 1 px under and just PAINTED_HEIGHT tall. The board fits at 100% with offset DEVICE_FIT, its short tile is
# too short at 50% for a whole corner below its header, and its body tile holds DEVICE_BODY_ROWS rows, fewer than the 16
# lines of its body, one of them long enough to wrap. Ink strokes of five points and of one lie right of the body tile.
DEVICE_BODY = "\n".join(["first line of the body", "second line", "a third line that is long enough to wrap around "
                         "the side of the tile once", "fourth", "fifth line", "sixth", "seventh line", "eighth",
                         "ninth line", "tenth", "eleventh line", "twelfth", "thirteenth line", "fourteenth",
                         "fifteenth line", "sixteenth"])
DEVICE_BODY_ROWS = 10
DEVICE_CARDS = [
    *(card(f"obj_edge{n}", "note", (221 * n, n, 200 + n, 100 + n), n + 1, 1, title=f"Edge {n}") for n in range(4)),
    card("obj_rect", "shape", (0, 160, 200, 100), 5, 1, kind="rect"),
    card("obj_arrow", "arrow", (240, 160, 203, 103), 6, 1,
         **{"from": dict(point=[240, 160]), "to": dict(point=[443, 263])}),
    card("obj_short", "note", (480, 160, 200, 50), 7, 1, title="Short"),
    ask("obj_ring", (0, 300, 300, 200), "Ring?", [("a", "A", None)],
        context=[{"object": "obj_edge1"}, {"object": "obj_rect"}, {"object": "obj_arrow"}]),
    *(card(f"obj_corner{n}", "note", (520 + 180 * n, 240, 160, PAINTED_HEIGHT - 1 + n), 8 + n, 1, title="Corner")
      for n in range(2)),
    card("obj_body", "note", (330, 300, 320, 200), 20, 1, title="Body", markdown=DEVICE_BODY),
    card("obj_scribble", "shape", (690, 320, 160, 80), 21, 1, kind="ink",
         points=[[0, 70, .5], [40, 10, .5], [80, 70, .5], [120, 10, .5], [160, 70, .5]]),
    card("obj_dot", "shape", (760, 440, 8, 8), 22, 1, kind="ink", points=[[4, 4]]),
]
DEVICE_FIT = (47, 58)
# Inward from each side of a tile, what its edge or ring borders; a shape or arrow has nothing inside.
TILE_SIDES = dict(top="header", left="body", right="body", bottom="body")
BARE_SIDES = dict.fromkeys(TILE_SIDES, "background")


def device_px(value, scale):
    """The device pixel boundary that GPUI rounds a logical coordinate to: the nearest, with halves toward zero."""
    scaled = value * scale
    return int(math.copysign(math.ceil(abs(scaled) - .5), scaled))


def stroke_px(width, scale):
    """How many device pixels across GPUI draws a stroke `width` logical pixels wide: rounded, and at least 1."""
    return max(1, device_px(width, scale))


def device_frame(frame, scale):
    """Where GPUI lays out logical `frame` on the device pixel grid, as (left, top, right, bottom): it rounds the
    position and the size, each as device_px does."""
    x, y, w, h = frame
    left, top = device_px(x, scale), device_px(y, scale)
    return left, top, left + device_px(w, scale), top + device_px(h, scale)


def hits_card(frame, radius, point):
    """Whether a click at logical `point` selects a card with `frame` and corner `radius`, as `in_card` in
    src/viewer.rs tests it."""
    (left, top, width, height), (x, y) = frame, point
    if not (left <= x < left + width and top <= y < top + height):
        return False
    dx = radius - min(x - left, left + width - x, radius)
    dy = radius - min(y - top, top + height - y, radius)
    return dx * dx + dy * dy <= radius * radius


def crossings(image, frame, scale, reach):
    """For each side of logical `frame`, the palette colors on a line of device pixels across its middle, from 4
    outside the side to `reach` + 4 inside it, as [name, count] runs. A pixel that matches no color is "?"."""
    x, y, w, h = frame
    left, top, right, bottom = device_frame(frame, scale)
    # Under a tile's header and its preview line.
    column, row = math.floor((x + w / 2) * scale), math.floor((y + h * .6) * scale)
    lines = dict(top=[(column, j) for j in range(top - 4, top + reach + 4)],
                 left=[(i, row) for i in range(left - 4, left + reach + 4)],
                 right=[(i, row) for i in range(right + 3, right - reach - 5, -1)],
                 bottom=[(column, j) for j in range(bottom + 3, bottom - reach - 5, -1)])
    sides = {}
    for side, points in lines.items():
        runs = sides[side] = []
        for point in points:
            name = next((name for name in COLORS if match(image.getpixel(point), name)), "?")
            if runs and runs[-1][0] == name:
                runs[-1][1] += 1
            else:
                runs.append([name, 1])
    return sides


def prove_device_pixels(box, display, viewer, endpoint, receipt):
    """At each of DEVICE_SCALES: every side of a titled tile has an edge as many device pixels wide as GPUI's own 1 px
    border; a selected tile, shape, and arrow each have one ring, as wide as GPUI's 2 px border on every side, which
    moves nothing inside the tile; a selected tile has the same top corners whether or not it paints its own surface;
    an ink stroke's line runs through its vertices, not along its bounds, and a one-point stroke is a dot; and a tile too
    short for a whole corner below its header paints its header only where a click selects it."""
    root = box.scratch / "device"
    root.mkdir()
    board = seed(box.home, root, DEVICE_CARDS)
    require(rpc(endpoint, "board.open", root=str(root)) ==
            dict(board=board, root=str(root), objects=len(DEVICE_CARDS)), "device-pixel board did not open")
    frames = {o["id"]: tuple(o["frame"][key] for key in "xywh") for o in DEVICE_CARDS}
    problems, results = [], receipt.setdefault("device_pixels", {})
    for scale in DEVICE_SCALES:
        name = f"device-{round(scale * 100)}"
        found = results[f"{scale:g}"] = {}
        hairline, ring = stroke_px(1, scale), stroke_px(2, scale)
        stats = receipt["viewers"][name] = {"expected_failures": 0}
        env = dict(display, GPUI_X11_SCALE_FACTOR=f"{scale:g}")
        with box.child(name, viewer, "--socket", endpoint, "--board", board, env=env) as (proc, log):
            window = Window(box, env, proc, scale)

            def at(id, zoom=1, offset=DEVICE_FIT):
                return tuple(v * zoom + d for v, d in zip(frames[id], (*offset, 0, 0)))

            def device_box(frame, inset=0):
                left, top, right, bottom = device_frame(frame, scale)
                return left + inset, top + inset, right - inset, bottom - inset

            def header_at(frame):
                x, y, w, _ = frame
                point = math.floor((x + w / 2) * scale), math.floor((y + 13) * scale)
                return lambda image: match(image.getpixel(point), "header")

            def accent(image, frame):
                return any(match(rgb, "selected") for rgb in image.crop(device_box(frame, -2)).getdata())

            def shows(label, condition, timeout=10):
                """The first capture within `timeout` s for which `condition` holds, or else None, and a problem."""
                def probe():
                    image = window.capture()
                    require(condition(image), label)
                    return image
                try:
                    return until(label, proc, probe, timeout)
                except AssertionError:
                    require(proc.poll() is None, f"{name}: viewer exited with {proc.returncode}")
                    problems.append(f"{scale:g}x: {label}")

            def sides(image, label, frame, color, inside, width):
                runs = found[label] = crossings(image, frame, scale, width)
                for side, line in runs.items():
                    if [run[0] for run in line] != ["background", color, inside[side]] or line[1][1] != width:
                        problems.append(f"{scale:g}x: the {side} of the {label} is {line} from outside in, not "
                                        f"{width} px of {color} between background and {inside[side]}")

            def save(image, label):
                image.save(box.out / f"41-{name}-{label}.png")

            def fitted():
                image = window.capture()
                require(header_at(at("obj_short"))(image), "board not fitted at 100%")
                return image

            # Fitted at 100%: each tile's edge, and GPUI's own border on the shape and the arrow.
            image = until(f"{name} fit", proc, fitted)
            save(image, "fit")
            for n in range(4):
                sides(image, f"tile {n} edge", at(f"obj_edge{n}"), "edge", TILE_SIDES, hairline)
            sides(image, "shape border", at("obj_rect"), "outline", BARE_SIDES, hairline)

            # The arrow draws its route, not its bounds: every side of its frame is bare backdrop, its line runs from
            # corner to corner, and it ends in a head at the far corner.
            arrow = at("obj_arrow")
            for side, line in crossings(image, arrow, scale, hairline).items():
                found[f"arrow {side}"] = line
                if [run[0] for run in line] != ["background"]:
                    problems.append(f"{scale:g}x: the {side} of the arrow's frame is {line}, not backdrop")
            ax, ay, aw, ah = arrow
            length = math.hypot(aw, ah)
            ux, uy = aw / length, ah / length

            def lit(point, radius=1.5):
                value = peak(image, (point[0] * scale, point[1] * scale), math.ceil(radius * scale))
                return STROKE_PEAK[0] <= value <= STROKE_PEAK[1]

            for t in (.3, .5, .7):
                if not lit((ax + aw * t, ay + ah * t)):
                    problems.append(f"{scale:g}x: the arrow's line is missing {t:g} of the way along it")
            tip = ax + aw, ay + ah
            for across in (-2.2, 2.2):
                if not lit((tip[0] - ux * 8 - uy * across, tip[1] - uy * 8 + ux * across), .6):
                    problems.append(f"{scale:g}x: the arrow's head is missing {across:+g} px across 8 px from its tip")
            if lit((tip[0] - ux * 8 - uy * 8, tip[1] - uy * 8 + ux * 8), .6):
                problems.append(f"{scale:g}x: the arrow's head is wider than a head")

            # Ink in the display's pixels: a stroke's line runs through its vertices and not along its bounds, and a
            # one-point stroke is a dot, with backdrop beside it. A frame may leave tiles of ink to the frames after.
            sx, sy, sw, sh = at("obj_scribble")
            dot_x, dot_y = at("obj_dot")[:2]
            marks = [(f"ink vertex {px},{py}", (sx + px, sy + py), 2, True) for px, py in ((40, 10), (80, 70), (120, 10))]
            marks += [("ink box top", (sx + sw / 2, sy + 1), 0, False),
                      ("ink box left", (sx + 1, sy + sh / 2), 0, False),
                      ("ink dot", (dot_x + 4, dot_y + 4), 1, True),
                      ("beside the ink dot", (dot_x + 10, dot_y + 4), 1, False)]

            def peaks(image):
                """The peak around each of `marks` in `image`, by its label."""
                return {label: peak(image, (point[0] * scale, point[1] * scale), math.ceil(radius * scale))
                        for label, point, radius, _ in marks}

            def inked(image):
                return all((STROKE_PEAK[0] <= value <= STROKE_PEAK[1]) if present else value <= 0x0c
                           for (_, _, _, present), value in zip(marks, peaks(image).values()))

            shown = shows("the ink strokes show their line and their dot", inked)
            found["ink"] = peaks(shown or window.capture())
            if shown is not None:
                save(shown, "ink")
            else:
                problems.append(f"{scale:g}x: ink peaks {found['ink']}")

            # A selected tile shows one ring over its surface, whether or not it paints the surface itself: the tiles
            # 1 px under PAINTED_HEIGHT and just that tall, at the same phase of the grid, have the same top corners.
            pair, corner, tops = [at(f"obj_corner{n}") for n in range(2)], round(8 * scale), {}
            for frame in pair:
                x, y, w, h = frame
                window.xdo("mousemove", "--window", window.id, math.floor((x + w / 2) * scale),
                           math.floor((y + h / 2) * scale), "click", 1)
                image = shows(f"a click selects only the {h:g} px tile",
                              lambda image, frame=frame: all(accent(image, f) == (f == frame) for f in pair))
                if image is None:
                    break
                save(image, f"corner-{h:g}-selected")
                left, top, right, _ = device_frame(frame, scale)
                # Each top corner's square of device pixels from 2 outside the tile, by where it lies from the tile's
                # top left device pixel.
                tops[h] = {(i - left, j - top): image.getpixel((i, j)) for j in range(top - 2, top + corner)
                           for i in (*range(left - 2, left + corner), *range(right - corner, right + 2))}
            if len(tops) == 2:
                (low, below), (high, painted) = tops.items()
                differ = [[*point, "#%02x%02x%02x" % below[point], "#%02x%02x%02x" % painted[point]]
                          for point in below if below[point] != painted[point]]
                found["selected corners"] = dict(heights=[low, high], pixels=len(below), differ=differ)
                if differ:
                    problems.append(f"{scale:g}x: the top corners of selected {low:g} and {high:g} px tiles differ at "
                                    f"{len(differ)} of {len(below)} device pixels, such as {differ[:3]}")
            window.xdo("key", "Escape")
            shows("Escape clears the selection", lambda image: not any(accent(image, frame) for frame in pair))

            # A tile with a long, many-row body: its interior is the same pixel for pixel selected or not, no text
            # reaches its side padding, and nothing shows past its rounded corners.
            body = at("obj_body")
            x, y, w, h = body
            window.xdo("mousemove", "--window", window.id, math.floor((x + w / 2) * scale),
                       math.floor((y + h / 2) * scale), "click", 1)
            picked = shows("a click selects the body tile", lambda image: accent(image, body))
            window.xdo("key", "Escape")
            plain = shows("Escape clears the body tile", lambda image: not accent(image, body))
            if picked is not None and plain is not None:
                save(picked, "body-selected")
                save(plain, "body-cleared")
                left, top, right, bottom = device_box(body, ring)
                corner = math.ceil(8 * scale)
                for crop in ((left + corner, top, right - corner, bottom), (left, top + corner, right, bottom - corner)):
                    if moved := ImageChops.difference(picked.crop(crop), plain.crop(crop)).getbbox():
                        problems.append(f"{scale:g}x: selecting the body tile changed what is inside its ring, at "
                                        f"{moved} in {crop}")
                left, top, right, bottom = device_frame(body, scale)
                slots, gap = body_slots(plain.crop((left + math.ceil(9 * scale), top + math.ceil(27 * scale),
                                                    right - math.ceil(9 * scale), bottom - math.ceil(1 * scale))), scale)
                found["body rows"] = sorted(slots)
                if slots != set(range(DEVICE_BODY_ROWS)) or gap:
                    problems.append(f"{scale:g}x: the body tile shows text rows {sorted(slots)}, not the first "
                                    f"{DEVICE_BODY_ROWS}, with ink in the gap at {gap}")
                # Nothing but the body color between the text and each side, as far as the padding reaches.
                for side, strip in (("left", (left + math.ceil(1 * scale), top + math.ceil(27 * scale),
                                              left + math.floor(8 * scale), bottom - math.ceil(9 * scale))),
                                    ("right", (right - math.floor(8 * scale), top + math.ceil(27 * scale),
                                               right - math.ceil(1 * scale), bottom - math.ceil(9 * scale)))):
                    if any(not match(pixel, "body") for pixel in plain.crop(strip).getdata()):
                        problems.append(f"{scale:g}x: the body tile's text reaches its {side} padding")
                radius = 8 * scale
                for label, image in (("plain", plain), ("selected", picked)):
                    outside = [(i, j) for i in range(left - 2, right + 2) for j in range(top - 2, bottom + 2)
                               if math.hypot(radius - min(i + .5 - left, right - i - .5, radius),
                                             radius - min(j + .5 - top, bottom - j - .5, radius)) > radius + 1.5
                               and not match(image.getpixel((i, j)), "background")]
                    if outside:
                        problems.append(f"{scale:g}x: the {label} body tile paints {len(outside)} pixels outside its "
                                        f"corners, such as {outside[:3]}")

            def chips(image):
                """The device row through the middle of each context chip in the open drawer, top to bottom."""
                x, rows, start = round((960 - 300 + 25) * scale), [], None
                for y in range(window.canvas_height + 1):
                    inside = y < window.canvas_height and match(image.getpixel((x, y)), "header")
                    if inside and start is None:
                        start = y
                    elif not inside and start is not None:
                        if y - start >= 10 * scale:
                            rows.append((start + y) // 2)
                        start = None
                return rows

            # Each context chip selects its object and centers it left of the drawer, at 100%.
            window.xdo("key", "h")
            image = shows("the drawer shows three context chips", lambda image: len(chips(image)) == 3)
            rows = chips(image) if image else []
            targets = ("obj_edge1", "tile", TILE_SIDES), ("obj_rect", "shape", BARE_SIDES), \
                ("obj_arrow", "arrow", BARE_SIDES)
            for row, (id, label, inside) in zip(rows, targets):
                w, h = frames[id][2:]
                frame = (330 - w / 2, 308 - h / 2, w, h)
                window.xdo("mousemove", "--window", window.id, round((960 - 300 + 36) * scale), row, "click", 1)
                image = shows(f"its chip selects the {label}", lambda image, frame=frame: accent(image, frame))
                if image is None:
                    continue
                save(image, f"{label}-selected")
                sides(image, f"selected {label} ring", frame, "selected", inside, ring)
                if id != "obj_edge1":
                    continue
                # Clearing the selection leaves the tile's header, title, body, and edge as they were inside the ring,
                # but for its corners. Escape closes the drawer, and again clears the selection.
                window.xdo("key", "Escape", "Escape")
                plain = shows("Escape clears the selection", lambda image, frame=frame: not accent(image, frame))
                if plain is not None:
                    save(plain, "tile-cleared")
                    left, top, right, bottom = device_box(frame, ring)
                    corner = math.ceil(8 * scale)
                    bands = (left + corner, top, right - corner, bottom), (left, top + corner, right, bottom - corner)
                    for crop in bands:
                        if moved := ImageChops.difference(image.crop(crop), plain.crop(crop)).getbbox():
                            problems.append(f"{scale:g}x: selecting the tile changed what is inside its ring, at "
                                            f"{moved} in {crop}")
                window.xdo("key", "h")
                shows("the drawer reopens with its chips in place", lambda image: chips(image) == rows)

            # At 50%, a tile too short for a whole corner below its header. GPUI rounds the tile's position and size to
            # whole device pixels, so every header pixel must be one that a click at its corner furthest into the tile
            # selects. The viewer agrees at each corner: such a click on the header pixel nearest the corner selects the
            # tile, and a click inside its bounds but outside its rounded corner selects nothing.
            window.xdo("key", "Escape", "Escape", "Home", "3")
            short = at("obj_short", .5, (480 - (480 - DEVICE_FIT[0]) * .5, 308 - (308 - DEVICE_FIT[1]) * .5))
            image = shows("the short tile shows at 50%",
                          lambda image: header_at(short)(image) and not accent(image, short))
            if image is not None:
                save(image, "short")
                left, top, right, bottom = device_box(short)
                header = [(i, j) for i in range(left - 2, right + 2) for j in range(top - 2, bottom + 2)
                          if match(image.getpixel((i, j)), "header")]
                x, y, w, h = short

                def furthest_in(i, j):
                    """The corner of device pixel (i, j) nearest the middle of the short tile."""
                    return i + ((i + .5) / scale < x + w / 2), j + ((j + .5) / scale < y + h / 2)

                def hits(point):
                    return hits_card(short, 8, (point[0] / scale, point[1] / scale))

                outside = [pixel for pixel in header if not hits(furthest_in(*pixel))]
                clicks = {}
                found["short tile"] = dict(frame=short, header_pixels=len(header), outside=outside, clicks=clicks)
                if outside:
                    problems.append(f"{scale:g}x: {len(outside)} of a short tile's {len(header)} header pixels lie "
                                    f"wholly outside the rounded corners a click selects, such as {outside[:3]}")
                for corner, (cx, cy) in {"top left": (x, y), "top right": (x + w, y), "bottom left": (x, y + h),
                                         "bottom right": (x + w, y + h)}.items():
                    pixel = min(header, key=lambda p: math.dist(((p[0] + .5) / scale, (p[1] + .5) / scale), (cx, cy)))
                    hit = furthest_in(*pixel)
                    miss = (left + 1 if cx == x else right - 2, top + 1 if cy == y else bottom - 2)
                    require(not hits(miss), f"{scale:g}x: {miss} is not outside the short tile's {corner} corner")
                    window.xdo("mousemove", "--window", window.id, *hit, "click", 1)
                    selected = shows(f"a click at {hit}, in the short tile's header pixel {pixel} nearest its {corner} "
                                     f"corner, selects it", lambda image: accent(image, short), timeout=3)
                    window.xdo("mousemove", "--window", window.id, *miss, "click", 1)
                    cleared = shows(f"a click at {miss}, outside the short tile's {corner} corner, selects nothing",
                                    lambda image: not accent(image, short), timeout=3)
                    clicks[corner] = dict(header_pixel=pixel, hit=hit, selected=selected is not None, miss=miss,
                                          cleared=cleared is not None)
            window.quit()
            loads, failures = status(log, stats)
            require(len(loads) == 1 and not failures,
                    f"{name}: expected one successful viewer load: {loads + failures}")
    require(not problems, "; ".join(problems))


def prove_drawer(box, viewer, easld, receipt, save):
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
        wire = LiveWire(proxy, endpoint).start(box, stack)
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


SSH_TARGET = "proof@remote-host"
# What the viewer must pass ssh before the socket's word: RemoteHost.relayArguments' options, then `nc -U -N`.
SSH_ARGS = ["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=10",
            "-o", "ServerAliveCountMax=3", "--", SSH_TARGET, "nc", "-U", "-N"]
SSH_QUOTED_SOCKET = "~/easl state/it's.sock"
# The socket's word in the remote command, without --host-socket and with SSH_QUOTED_SOCKET.
SSH_SOCKET_WORDS = {None: '"$HOME"/.local/state/easl/easl.sock',
                    SSH_QUOTED_SOCKET: "\"$HOME\"/'easl state/it'\\''s.sock'"}
FAKE_SSH = r'''
"""ssh for the --ssh proof. It records how the viewer ran it, with every relay that ran before it and still has a
process, even an unreaped one, and requires the exact arguments the viewer must pass. Then it has a shell split the
remote command, as sshd has the host's login shell do, and relays stdin and stdout to the socket that command names, as
`nc -U` does. Unlike `nc -N`, it keeps the socket open once stdin ends, so that only the viewer can end it. Each request
the viewer sends is recorded too."""
import json
import os
import select
import socket
import subprocess
import sys
from pathlib import Path

config = json.loads((Path(__file__).parent / "ssh.json").read_text())
args = sys.argv[1:]
calls = Path(config["calls"])
earlier = [json.loads(line)["pid"] for line in calls.read_text().splitlines()] if calls.exists() else []
with calls.open("a") as log:
    log.write(json.dumps(dict(pid=os.getpid(), args=args,
                              running=[pid for pid in earlier if Path(f"/proc/{pid}").exists()])) + "\n")


def refuse(problem):
    print(f"fake ssh: {problem}", file=sys.stderr, flush=True)
    sys.exit(255)


if args[:-1] != config["prefix"] or args[-1] not in config["sockets"]:
    refuse(f"unexpected arguments {args!r}")
# sshd joins the words after the target with spaces for the shell to split again.
command = " ".join(args[len(config["prefix"]) - 3:])
words = subprocess.run(["/bin/sh", "-c", 'printf "%s\\0" ' + command], env=dict(HOME=config["home"], PATH=os.defpath),
                       capture_output=True, check=True).stdout.split(b"\0")[:-1]
path = config["sockets"][args[-1]]
if words != [b"nc", b"-U", b"-N", os.fsencode(path)]:
    refuse(f"the host's shell read {words!r}")
host = socket.socket(socket.AF_UNIX)
host.connect(path)
reading, pending = True, b""
while True:
    ready = select.select([host, 0] if reading else [host], [], [])[0]
    if 0 in ready:
        chunk = os.read(0, 65536)
        if chunk:
            *lines, pending = (pending + chunk).split(b"\n")
            with open(config["traffic"], "a") as log:
                for line in lines:
                    log.write(json.dumps(dict(pid=os.getpid(), request=json.loads(line))) + "\n")
            host.sendall(chunk)
        else:
            reading = False
    if host in ready:
        chunk = host.recv(65536)
        if not chunk:
            break
        view = memoryview(chunk)
        while view:
            view = view[os.write(1, view):]
'''


def prove_ssh(box, viewer, easld, receipt, save):
    """Open the synthetic board with `--ssh`, through a fake `ssh` first on the viewer's PATH that relays to a private
    easld and outlives the end of its input: a live load and a host edit, the relay's death, R, a quoted --host-socket,
    and R pressed three times on an unavailable board. No relay may start while an earlier one still has a process, and
    each viewer must have killed and reaped its relay by the time it exits."""
    remote = box.scratch / "remote"
    endpoint = remote / ".local" / "state" / "easl" / "easl.sock"
    endpoint.parent.mkdir(mode=0o700, parents=True)
    quoted = remote / "easl state" / "it's.sock"
    quoted.parent.mkdir(mode=0o700)
    quoted.symlink_to(endpoint)
    root = box.scratch / "board"
    root.mkdir()
    board = seed(box.home, root)
    box.identities[board] = "<board>"
    bin_dir = box.scratch / "bin"
    bin_dir.mkdir(mode=0o700)
    calls, traffic = box.scratch / "ssh-calls.jsonl", box.scratch / "ssh-traffic.jsonl"
    save_json(bin_dir / "ssh.json", dict(calls=str(calls), traffic=str(traffic), home=str(remote), prefix=SSH_ARGS,
                                         sockets={SSH_SOCKET_WORDS[None]: str(endpoint),
                                                  SSH_SOCKET_WORDS[SSH_QUOTED_SOCKET]: str(quoted)}))
    fake_ssh = bin_dir / "ssh"
    fake_ssh.write_text(f"#!{sys.executable}{FAKE_SSH}", encoding="utf-8")
    fake_ssh.chmod(0o700)

    def relays():
        return [json.loads(line) for line in calls.read_text().splitlines()] if calls.exists() else []

    def gone(*pids):
        for pid in pids:
            require(not Path(f"/proc/{pid}").exists(), f"relay {pid} is still running or unreaped")

    with ExitStack() as stack:
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the fixture")
        snapshot = rpc(endpoint, "board.get", board=board)
        require(fields(snapshot) == fields(dict(board=board, root=str(root), revision=REVISION, objects=CARDS)),
                "easld did not load the fixture")
        display, viewer_env = software_display(box, stack)
        env = dict(viewer_env, PATH=f"{bin_dir}:{os.defpath}")

        def edit(current):
            """Move the archived question, which the viewer hides, so that only the revision shows the edit."""
            row = next(o for o in current["objects"] if o["id"] == "obj_archived")
            rpc(endpoint, "object.update", id=row["id"], rev=row["rev"], frame=dict(x=row["frame"]["x"] + 1))
            edited = rpc(endpoint, "board.get", board=board)
            require(edited["revision"] > current["revision"], "host did not advance the board")
            return edited

        def live(window, stale=False):
            def check(image):
                return dict(**scene(1)(image), **footer(window, image, stale))
            return check

        # Each exits 2 before it opens a window or starts ssh; a window would keep it running past `run`'s timeout.
        for target, problem in (("-oProxyCommand=false", b"starts with -"), ("ssh:deckbox", b"URI"),
                                ("urn:example:host", b"URI"), ("mailto:fixture@example.test", b"URI")):
            refused = box.run(viewer, "--ssh", target, "--board", board, env=env)
            require(refused.returncode == 2 and problem in refused.stderr and not relays(),
                    f"viewer did not refuse the ssh target {target}: {refused}")

        stats = receipt["viewers"]["ssh"] = {"expected_failures": 1}
        started = time.monotonic()
        with box.child("ssh-viewer", viewer, "--ssh", SSH_TARGET, "--board", board, env=env) as (proc, log):
            def loaded(revision):
                require(f"board.get loaded board={board} revision={revision} objects={len(CARDS)} " in log.read_text(),
                        f"viewer did not load revision {revision}")

            window = Window(box, display, proc)
            frame(window, receipt, "ssh-01-live", live(window), started)
            loaded(snapshot["revision"])
            first = relays()
            require([call["args"] for call in first] == [SSH_ARGS + [SSH_SOCKET_WORDS[None]]],
                    f"viewer ran ssh as {first}")
            edited = edit(snapshot)
            until("live edit over ssh", proc, lambda: loaded(edited["revision"]))

            started = time.monotonic()
            os.kill(first[0]["pid"], signal.SIGKILL)
            frame(window, receipt, "ssh-02-relay-killed", live(window, stale=True), started)
            until("killed relay reaped", proc, lambda: gone(first[0]["pid"]))
            until("disconnect diagnostic", proc, lambda: require(
                re.search(r"^board stream failed: read board stream: .*; relay signal: 9\b", log.read_text(), re.M),
                "the disconnect does not name the relay's signal"))
            latest = edit(edited)
            require(len(relays()) == 1, "viewer started another relay without R")

            started = time.monotonic()
            window.xdo("key", "r")
            frame(window, receipt, "ssh-03-live-after-retry", live(window), started)
            until("retry over ssh", proc, lambda: loaded(latest["revision"]))
            retried = relays()
            require(len(retried) == 2 and retried[1]["args"] == retried[0]["args"] and
                    retried[1]["pid"] != retried[0]["pid"], f"R did not start one new relay: {retried}")
            window.quit()
            gone(*(call["pid"] for call in relays()))
            loads, failures = status(log, stats)
            require(len(loads) == 3 and len(failures) == 1, f"unexpected viewer diagnostics: {loads + failures}")
            stats["diagnostic"] = box.normalize(failures[0])

        stats = receipt["viewers"]["ssh-quoted"] = {"expected_failures": 0}
        started = time.monotonic()
        with box.child("ssh-quoted-viewer", viewer, "--ssh", SSH_TARGET, "--host-socket", SSH_QUOTED_SOCKET,
                       "--board", board, env=env) as (proc, log):
            window = Window(box, display, proc)
            frame(window, receipt, "ssh-04-quoted-host-socket", live(window), started)
            window.quit()
            gone(*(call["pid"] for call in relays()))
            loads, failures = status(log, stats)
            require(len(loads) == 1 and not failures, f"unexpected viewer diagnostics: {loads + failures}")
        quoted_relays = relays()[2:]
        require([call["args"] for call in quoted_relays] == [SSH_ARGS + [SSH_SOCKET_WORDS[SSH_QUOTED_SOCKET]]],
                f"viewer ran ssh as {quoted_relays}")

        stats = receipt["viewers"]["ssh-unavailable"] = {"expected_failures": 2}
        started = time.monotonic()
        with box.child("ssh-unavailable-viewer", viewer, "--ssh", SSH_TARGET, "--board", MISSING_BOARD,
                       env=env) as (proc, log):
            def unavailable(image):
                rgb = image.getpixel((40, 34))
                require(match(rgb, "error"), f"expected the unavailable board's card, got {rgb}")
                return dict(card_rgb=rgb, **footer(window, image, stale=True))

            def refusals(count):
                found = log.read_text().count("board.get failed: board unavailable (not_found)")
                require(found == count, f"viewer read the missing board {found} times, not {count}")

            window = Window(box, display, proc)
            frame(window, receipt, "ssh-05-unavailable", unavailable, started)
            until("unavailable board over ssh", proc, lambda: refusals(1))
            # The link and its relay are still up. Each R would replace them, but only the first counts: the next
            # link may start only once the viewer has killed and reaped the last relay.
            started = time.monotonic()
            window.xdo("key", "--delay", 0, "r", "r", "r")
            until("retry of the unavailable board", proc, lambda: refusals(2))
            frame(window, receipt, "ssh-06-unavailable-after-retry", unavailable, started)
            time.sleep(.5)
            window.quit()
            gone(*(call["pid"] for call in relays()))
            loads, failures = status(log, stats)
            require(not loads and len(failures) == 2, f"unexpected viewer diagnostics: {loads + failures}")
        every = relays()
        require(len(every) == 5 and every[4]["args"] == every[3]["args"] == SSH_ARGS + [SSH_SOCKET_WORDS[None]],
                f"R pressed three times did not start exactly one relay: {every[3:]}")
        require(not any(call["running"] for call in every), f"a relay started while an earlier one ran: {every}")

        pids = [call["pid"] for call in every]
        requests = [json.loads(line) for line in traffic.read_text().splitlines()]
        methods = [(pids.index(row["pid"]) + 1, row["request"]["method"]) for row in requests]
        require(methods == [(1, "events.subscribe"), (1, "board.get"), (1, "board.get"),
                            *((link, method) for link in range(2, 6) for method in ("events.subscribe", "board.get"))],
                f"expected only explicit read-only traffic on each relay: {methods}")
        require([row["request"]["params"]["board"] for row in requests] == [board] * 7 + [MISSING_BOARD] * 4,
                "viewer named another board")
        require(rpc(endpoint, "board.get", board=board) == latest, "viewer changed the board")
        receipt["ssh"] = dict(target=SSH_TARGET, relays=[call["args"] for call in every], requests=methods,
                              host_revisions=[snapshot["revision"], edited["revision"], latest["revision"]],
                              board_unchanged_by_viewer=True, relays_reaped_before_the_next_started=True,
                              relays_reaped_before_their_viewer_exited=True)


PERF_SEED = 600
PERF_GRID = (28, 20)  # columns × rows: 560 tiles
PERF_ARROWS = 40
PERF_RUNS = 3
PERF_LAPS = 5
PERF_SPREAD = .15
# Space-drags from the canvas center. Every four return the camera to where they started.
PERF_PANS = [(200, 0), (0, 150), (-200, 0), (0, -150)] * 5
# Fit, then each zoom preset in turn, five times over: every key is a zoom change that draws a frame.
PERF_PRESETS = ["Home", "2", "3", "4"] * 5
# Each phase: its name, the key that starts it, and what each of its laps sends.
PERF_PHASES = (("pan-fit", None, PERF_PANS), ("zoom-25", "2", PERF_PANS), ("zoom-50", "3", PERF_PANS),
               ("zoom-100", "4", PERF_PANS), ("presets", None, PERF_PRESETS))
ZOOM_PRESETS = (.1, .25, .5, 1.)  # Camera::ZOOM_PRESETS in src/model.rs: keys 1 to 4
# Camera checkpoints compare only pixels whose centers are at least PERF_INSET from the frame of every tile and arrow,
# or that far inside a tile and PERF_CORNER_INSET inside its rounded corners. GPUI puts each edge of a tile on a whole
# pixel, up to 1 px from where the camera places it, and smooths only the corners, so a camera 1 px off can pass but
# not one 2 px off.
PERF_INSET = 1
PERF_CORNER_INSET = 1.5
# An arrow's head and the edge of its stroke reach up to this many px past its frame, as ARROW_REACH in src/viewer.rs.
PERF_ARROW_REACH = 8
PERF_KINDS = ("note", "note", "terminal", "code", "browser", "image", "html", "diagram", "changes")
PERF_WORDS = ("anchor arrow board budget cache camera canvas drawer frame glyph group host label layout "
              "offset pan pixel preview render revision selection shader snapshot socket stream tile viewer "
              "zoom").split()
# Every run must stay at or under these: the highest of 18 lavapipe runs times 1.25, rounded up to the next 10 ms
# or whole MiB. See the README.
PERF_BUDGET = dict(first_frame_ms=460, peak_rss_kib=205 * 1024, cpu_ms={
    "open": 200, "pan-fit": 500, "zoom-25": 290, "zoom-50": 370, "zoom-100": 240, "presets": 250})


def perf_cards():
    """A seeded board: a grid of 560 tiles with titles and previews, and 40 arrows to right-hand neighbours."""
    rng = random.Random(PERF_SEED)

    def words(low, high):
        return " ".join(rng.choice(PERF_WORDS) for _ in range(rng.randint(low, high)))

    columns, rows = PERF_GRID
    tiles = []
    for index in range(columns * rows):
        row, column = divmod(index, columns)
        w, h = rng.randrange(240, 361, 8), rng.randrange(160, 261, 4)
        frame = (column * 400 + rng.randrange(0, 401 - w, 4), row * 300 + rng.randrange(0, 301 - h, 4), w, h)
        kind = rng.choice(PERF_KINDS)
        if kind == "note":
            props = dict(title=words(1, 8), markdown="\n".join(words(4, 60) for _ in range(rng.randint(1, 8))))
        elif kind == "terminal":
            props = dict(name=words(1, 3), command=words(2, 40).split(), agent=dict(model=rng.choice(PERF_WORDS)))
        elif kind in ("code", "image"):
            props = dict(path=f"{rng.choice(PERF_WORDS)}/{words(1, 4).replace(' ', '_')}."
                              f"{'rs' if kind == 'code' else 'png'}")
        else:
            props = dict(title=words(1, 12))
        tiles.append(card(f"obj_perf{index:03d}", kind, frame, index + 1, 1, **props))
    arrows = []
    # Point ends keep the host from rerouting the arrows when it loads the board.
    starts = [index for index in range(len(tiles)) if index % columns < columns - 1]
    for index, tile in enumerate(sorted(rng.sample(starts, PERF_ARROWS))):
        left, right = tiles[tile]["frame"], tiles[tile + 1]["frame"]
        ax, ay = left["x"] + left["w"], left["y"] + left["h"] // 2
        bx, by = right["x"], right["y"] + right["h"] // 2
        arrows.append(card(f"obj_arrow{index:02d}", "arrow", (ax, min(ay, by), bx - ax, abs(by - ay)), 1000 + index, 1,
                           **{"from": dict(point=[ax, ay]), "to": dict(point=[bx, by])}))
    return tiles + arrows


def cpu_ms(pid):
    """User plus system time the process and all of its threads have used so far, from /proc/<pid>/stat."""
    stat = Path(f"/proc/{pid}/stat").read_text()
    user, system = stat[stat.rindex(")") + 2:].split()[11:13]
    return (int(user) + int(system)) * 1000 // os.sysconf("SC_CLK_TCK")


def peak_rss_kib(pid):
    return int(re.search(r"^VmHWM:\s+(\d+) kB$", Path(f"/proc/{pid}/status").read_text(), re.M)[1])


def quiet(proc, still=.25, timeout=10):
    """Wait until the process has used no CPU for `still` seconds."""
    deadline = time.monotonic() + timeout
    last, since = cpu_ms(proc.pid), time.monotonic()
    while time.monotonic() - since < still:
        require(proc.poll() is None, f"viewer exited with {proc.returncode}")
        require(time.monotonic() < deadline, "viewer did not go idle")
        time.sleep(.02)
        if (now := cpu_ms(proc.pid)) != last:
            last, since = now, time.monotonic()


class PerfBoard:
    """Where the viewer must draw the perf board under each camera, as `Camera` in src/model.rs places it.

    A camera is (zoom, x, y): board point (bx, by) lands on canvas pixel (bx × zoom + x, by × zoom + y). A capture
    shows a camera when every canvas pixel whose center is PERF_INSET or more inside a tile, and PERF_CORNER_INSET or
    more inside its rounded corners, is painted, every pixel whose center is PERF_INSET or more from all tiles and
    arrows is backdrop, and each tile shows its body color near its lower right corner and, from 50%, where the viewer
    draws a header, its header color near its upper right corner.
    """

    def __init__(self, objects):
        self.frames = [(o["type"] == "arrow", *(o["frame"][key] for key in "xywh")) for o in objects]
        self.views = {}

    def fit(self, window):
        """The camera on open and on Home: the largest preset at or under the zoom that fits the board, centered."""
        left, top = (min(frame[index] for frame in self.frames) for index in (1, 2))
        width = max(x + w for _, x, _, w, _ in self.frames) - left
        height = max(y + h for _, _, y, _, h in self.frames) - top

        def inner(extent):
            return extent - min(48., extent / 2)

        limit = min(inner(window.width) / width, inner(window.canvas_height) / height)
        zoom = next((preset for preset in reversed(ZOOM_PRESETS) if preset <= limit), limit)
        return zoom, window.width / 2 - (left + width / 2) * zoom, window.canvas_height / 2 - (top + height / 2) * zoom

    def after(self, window, camera, move):
        """The camera after Home, a zoom preset key around the canvas center, or a (dx, dy) Space-drag."""
        zoom, x, y = camera
        if move == "Home":
            return self.fit(window)
        if isinstance(move, str):
            scale = ZOOM_PRESETS[int(move) - 1]
            if scale == zoom:
                return camera
            cx, cy = window.width / 2, window.canvas_height / 2
            return scale, cx - (cx - x) / zoom * scale, cy - (cy - y) / zoom * scale
        return zoom, x + move[0], y + move[1]

    def view(self, window, camera):
        """Masks of the canvas pixels that must be painted and of those that must be backdrop, and tile colors."""
        key = window.width, window.canvas_height, camera
        if key not in self.views:
            self.views[key] = self.draw(window.width, window.canvas_height, camera)
        return self.views[key]

    def draw(self, width, height, camera):
        zoom, dx, dy = camera
        painted, drawn = Image.new("L", (width, height)), Image.new("L", (width, height))
        fill, cover = ImageDraw.Draw(painted), ImageDraw.Draw(drawn)
        colors = []
        for arrow, x, y, w, h in self.frames:
            # The viewer draws an arrow's route inside its frame, at least 1 px wide and high; its head and the edge of
            # its stroke reach up to PERF_ARROW_REACH past it.
            least, reach = (1, PERF_ARROW_REACH) if arrow else (0, 0)
            x, y, w, h = x * zoom + dx, y * zoom + dy, max(w * zoom, least), max(h * zoom, least)
            if x >= width or y >= height or x + w <= 0 or y + h <= 0:
                continue
            # Pixel (i, j) has its center at (i + .5, j + .5).
            cover.rectangle((math.floor(x - PERF_INSET - reach - .5) + 1, math.floor(y - PERF_INSET - reach - .5) + 1,
                             math.ceil(x + w + PERF_INSET + reach - .5) - 1,
                             math.ceil(y + h + PERF_INSET + reach - .5) - 1), fill=255)
            if arrow:
                continue
            # `radius` in src/viewer.rs rounds each corner of a titled tile by up to 8 pixels. A tile too small or far
            # out for its title is square.
            titled = zoom >= .5 and w >= 64 and h >= 20
            radius = min(8, w / 2, h / 2) if titled else 0
            arc = max(radius - PERF_CORNER_INSET, 0)
            for row in range(max(math.ceil(y + PERF_INSET - .5), 0),
                             min(math.floor(y + h - PERF_INSET - .5), height - 1) + 1):
                # How far the row's centers reach into the top or bottom corners.
                into = max(y + radius - (row + .5), row + .5 - (y + h - radius))
                if into <= 0:
                    left, right = x + PERF_INSET, x + w - PERF_INSET
                else:
                    reach = math.sqrt(max(arc * arc - into * into, 0))
                    left, right = x + radius - reach, x + w - radius + reach
                if (first := math.ceil(left - .5)) <= (last := math.floor(right - .5)):
                    fill.rectangle((first, row, last, row), fill=255)
            samples = [((x + w - 4, y + h - 4), "body")]
            if titled:
                samples.append(((x + w - 4, y + 12), "header"))
            for point, color in samples:
                point = tuple(map(math.floor, point))
                if 0 <= point[0] < width and 0 <= point[1] < height:
                    colors.append((point, color))
        bare = ImageChops.invert(drawn)
        counts = painted.histogram()[255], bare.histogram()[255]
        require(min(counts) >= 1000, f"camera {camera} shows too few tile or backdrop pixels to check: {counts}")
        return painted, bare, colors

    def check(self, window, camera):
        """A capture of `window` that shows the board under `camera`."""
        image = window.capture()
        painted, bare, colors = self.view(window, camera)
        canvas = image.crop((0, 0, window.width, window.canvas_height))
        red, green, blue = ImageChops.difference(canvas, Image.new("RGB", canvas.size, COLORS["background"])).split()
        backdrop = ImageChops.lighter(ImageChops.lighter(red, green), blue).point(lambda v: 255 if v <= 4 else 0)
        hidden = ImageChops.multiply(painted, backdrop).histogram()[255]
        stray = ImageChops.multiply(bare, ImageChops.invert(backdrop)).histogram()[255]
        wrong = [f"{color} at {point} is {image.getpixel(point)}" for point, color in colors
                 if not match(image.getpixel(point), color)]
        require(not (hidden or stray or wrong),
                f"capture is not the board at zoom {camera[0]:g}, offset ({camera[1]:.1f}, {camera[2]:.1f}): "
                f"{hidden} tile pixels show backdrop, {stray} backdrop pixels show paint, {len(wrong)} of "
                f"{len(colors)} tile colors differ{'; first ' + wrong[0] if wrong else ''}")
        return image


class PerfViewer:
    """One run on the perf board: fresh viewer processes, the camera each input must reach, and the CPU time and
    peak memory of each phase in `record`, which the manifest holds while it grows."""

    def __init__(self, box, stack, display, viewer_env, command, loaded, layout, run, save):
        self.box, self.stack, self.display, self.viewer_env = box, stack, display, viewer_env
        self.command, self.loaded, self.layout, self.save = command, loaded, layout, save
        self.record = dict(run=run, launches=[], phases=[])
        self.proc = None

    def show(self):
        """Wait for a capture of the board under the camera that the inputs so far lead to."""
        self.image = until("camera checkpoint", self.proc, lambda: self.layout.check(self.window, self.camera))

    def launch(self):
        """Quit the run's earlier viewer, then start a fresh one and time it until it idles on the fitted board."""
        if self.proc:
            self.quit()
        launches = self.record["launches"]
        started = time.monotonic()
        self.proc, self.log = self.stack.enter_context(self.box.child(
            f"viewer-{self.record['run']}-{len(launches) + 1}", *self.command, env=self.viewer_env))
        self.window = Window(self.box, self.display, self.proc)
        self.camera = self.layout.fit(self.window)
        self.show()
        first_frame_ms = elapsed(started)
        quiet(self.proc)
        launches.append(dict(cpu_ms=cpu_ms(self.proc.pid), first_frame_ms=first_frame_ms))

    def turn(self):
        """Raise and focus this viewer's window, then wait until it is idle on its camera."""
        self.window.xdo("windowraise", self.window.id, "windowfocus", "--sync", self.window.id)
        quiet(self.proc)
        self.show()

    def measure(self, moves):
        """CPU time from before the first move until the viewer idles after the last. A move is a key or a (dx, dy)
        Space-drag from the canvas center, and waits for a frame of the camera it leads to."""
        before = cpu_ms(self.proc.pid)
        for move in moves:
            if isinstance(move, str):
                self.window.xdo("key", move)
            else:
                start = (self.window.width // 2, self.window.canvas_height // 2)
                self.window.drag(start, (start[0] + move[0], start[1] + move[1]))
            self.camera = self.layout.after(self.window, self.camera, move)
            self.show()
        quiet(self.proc)
        return cpu_ms(self.proc.pid) - before

    def begin(self, name, action, **detail):
        self.phase = dict(phase=name, action=action, **detail)
        self.record["phases"].append(self.phase)

    def checkpoint(self, cpu):
        """End the phase on `cpu` ms with its camera, peak memory, and a PNG, and publish the manifest."""
        zoom, x, y = self.camera
        self.phase.update(cpu_ms=cpu, camera=dict(zoom=zoom, offset=[round(x, 3), round(y, 3)]),
                          peak_rss_kib=peak_rss_kib(self.proc.pid))
        self.image.save(self.box.out / f"run{self.record['run']}-{self.phase['phase']}.png")
        self.save()

    def quit(self):
        self.turn()
        self.window.quit()
        loads, failures = status(self.log, {})
        load = re.fullmatch(re.escape(self.loaded) + r"(\d+(?:\.\d+)?)", loads[0] if len(loads) == 1 else "")
        require(load and not failures, f"expected one successful viewer load: {loads + failures}")
        return float(load[1])

    def finish(self):
        """Quit the run's last viewer, complete the run's record, and publish the manifest."""
        board_get_ms = self.quit()
        self.record.update(
            first_frame_ms=statistics.median(launch["first_frame_ms"] for launch in self.record["launches"]),
            viewer_board_get_ms=board_get_ms, peak_rss_kib=self.record["phases"][-1]["peak_rss_kib"])
        self.save()


def perf_journey(viewers, laps):
    """Every viewer opens and fits the board, pans at fit zoom, zooms to each preset and pans again, then cycles
    through fit and the presets.

    The viewers take turns launch by launch and lap by lap, so a change in the shared host's load lands on all of
    them alike. Each keeps its last launch for the camera journey. `open` counts each viewer's mean launch. Any
    other phase counts all it sent, from the zoom key that starts it to its last lap, divided by its laps, which
    evens out both a burst of load from another process and the rounding to whole ticks.
    """
    for _ in range(laps):
        for viewer in viewers:
            viewer.launch()
    for viewer in viewers:
        launches = [launch["cpu_ms"] for launch in viewer.record["launches"]]
        viewer.begin("open", f"{laps} launches; fit on open", launch_cpu_ms=launches)
        viewer.checkpoint(round(statistics.mean(launches), 1))
    for name, key, moves in PERF_PHASES:
        kind = "Space-drags" if isinstance(moves[0], tuple) else "zoom keys"
        for viewer in viewers:
            viewer.begin(name, f"{f'{key}: zoom preset, then ' if key else ''}{laps} laps of {len(moves)} {kind}",
                         lap_cpu_ms=[])
            if key:
                viewer.turn()
                viewer.phase["preset_cpu_ms"] = viewer.measure([key])
        for _ in range(laps):
            for viewer in viewers:
                viewer.turn()
                viewer.phase["lap_cpu_ms"].append(viewer.measure(moves))
        for viewer in viewers:
            spent = viewer.phase.get("preset_cpu_ms", 0) + sum(viewer.phase["lap_cpu_ms"])
            viewer.checkpoint(round(spent / laps, 1))


def perf_problems(manifest):
    """Summarize the measured runs in the manifest, and list each metric that strays from its median or budget."""
    runs = manifest["runs"]
    metrics = {"first_frame_ms": [run["first_frame_ms"] for run in runs],
               "peak_rss_kib": [run["peak_rss_kib"] for run in runs]}
    for index, phase in enumerate(runs[0]["phases"]):
        metrics[f"cpu_ms.{phase['phase']}"] = [run["phases"][index]["cpu_ms"] for run in runs]
    problems = []
    summary = manifest["summary"] = {}
    for name, values in metrics.items():
        median = statistics.median(values)
        group, _, key = name.partition(".")
        budget = PERF_BUDGET[group][key] if key else PERF_BUDGET[group]
        # A median of 0 is under one tick: nothing measured to hold the runs to.
        spread = max(abs(value - median) for value in values) / median if median > 0 else None
        summary[name] = dict(values=values, median=median, spread=None if spread is None else round(spread, 3),
                             budget=budget)
        if spread is None:
            problems.append(f"{name} is unresolved: its median is {median}, so the runs cannot be compared: {values}")
        # Wall-clock first-frame time is budgeted but too load-sensitive to hold to the spread.
        elif name != "first_frame_ms" and spread > PERF_SPREAD:
            problems.append(f"{name} varies {spread:.0%} from its median across runs: {values}")
        if max(values) > budget:
            problems.append(f"{name} exceeds its budget of {budget}: {values}")
    return problems


def prove_perf(box, viewer, easld, manifest, save):
    root = box.scratch / "board"
    root.mkdir()
    endpoint = box.scratch / "easl.sock"
    cards = perf_cards()
    board = seed(box.home, root, cards, stored_root=root.name)
    box.identities[board] = "<board>"
    fixture = json.loads((box.home / "boards" / f"{board}.json").read_text())
    fixture["id"] = "viewer-perf-v1"
    manifest.update(
        schema_version=1, api_version=2, dpi=DPI, backend="x11/xvfb/lavapipe", pins=pins(),
        executable_sha256={"easl-desktop": sha256(viewer), "easld": sha256(easld)},
        fixture=dict(id=fixture["id"], seed=PERF_SEED, tiles=len(cards) - PERF_ARROWS, arrows=PERF_ARROWS,
                     sha256=hashlib.sha256(json.dumps(fixture, sort_keys=True).encode()).hexdigest()),
        journey=dict(laps=PERF_LAPS, phases=[dict(phase=name, key=key, lap=moves) for name, key, moves in PERF_PHASES]),
        checkpoint=f"after each launch, key, and drag, a capture where every canvas pixel whose center is {PERF_INSET} "
                   f"px or more inside a fixture tile, and {PERF_CORNER_INSET} px or more inside its rounded corners, "
                   "is painted, every pixel whose center is that far from all tiles and arrows is backdrop, and each "
                   "tile shows its body color, and from 50% its header color, where the camera puts it",
        timing={"cpu_ms": "user + system time of every viewer thread from /proc/<pid>/stat, in 10 ms ticks: open "
                          "is a run's mean launch until idle on the fitted board; any other phase is the CPU of its "
                          "zoom key, if it has one, plus that of all its laps, each until idle, divided by its laps",
                "peak_rss_kib": "VmHWM from /proc/<pid>/status",
                "first_frame_ms": "each run's median launch until the first capture that shows the fitted board; "
                                  "includes capture overhead"},
        budget=PERF_BUDGET, warmup=None, runs=[])
    save()
    with ExitStack() as stack:
        display, viewer_env = software_display(box, stack)
        manifest["lavapipe_threads"] = int(display["LP_NUM_THREADS"])
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root)) == dict(board=board, root=str(root), objects=len(cards)),
                "easld did not open the perf fixture")
        snapshot = rpc(endpoint, "board.get", board=board)
        require(fields(snapshot) == fields(dict(board=board, root=str(root), revision=REVISION, objects=cards)),
                "easld did not load the perf fixture unchanged")
        layout = PerfBoard(snapshot["objects"])
        command = (viewer, "--socket", endpoint, "--board", board)
        loaded = f"board.get loaded board={board} revision={REVISION} objects={len(cards)} elapsed_ms="

        def start(viewers, run):
            return PerfViewer(box, viewers, display, viewer_env, command, loaded, layout, run, save)

        # Run 0 fills Mesa's shader cache and the page cache in this private home; only later runs count.
        with ExitStack() as viewers:
            warmup = start(viewers, 0)
            manifest["warmup"] = warmup.record
            perf_journey([warmup], 1)
            warmup.finish()
        with ExitStack() as viewers:
            runs = [start(viewers, run) for run in range(1, PERF_RUNS + 1)]
            manifest["runs"] = [run.record for run in runs]
            perf_journey(runs, PERF_LAPS)
            for run in runs:
                run.finish()
        require(rpc(endpoint, "board.get", board=board) == snapshot, "viewer changed the perf board")
        require(not any((box.home / "zmx").glob("*")), "perf journey created terminal session files")
    require(manifest["executable_sha256"] == {"easl-desktop": sha256(viewer), "easld": sha256(easld)},
            "a supplied executable changed during the perf journey")
    problems = perf_problems(manifest)
    require(not problems, "; ".join(problems))


def run_capture_set(args):
    box = None
    try:
        with scratch_dir() as temp, Sandbox(temp, None) as box:
            viewer, easld = (path.resolve(strict=True) for path in (args.viewer, args.easld))
            for path in (viewer, easld):
                require(path.is_file() and os.access(path, os.X_OK), f"not an executable file: {path}")
                with path.open("rb") as file:
                    require(file.read(4) == b"\x7fELF", f"not a native Linux executable: {path}")
            args.out.mkdir(mode=0o700)
            result = capture_set(box, viewer, easld, args.out)
        # A print that fails or is interrupted fails the command, so a manifest appears only once PASS is out.
        say(f"PASS: native X11 capture set in {args.out}")
        with interrupts:
            publish(args.out / "manifest.json", result)
            interrupts.commit()
    except (AssertionError, ImportError, KeyError, OSError, ValueError, subprocess.SubprocessError,
            KeyboardInterrupt) as error:
        raise SystemExit(box.normalize(str(error)) if box else str(error)) from None


def record(args, proof, done, receipt, name):
    """Run `proof` in a private sandbox, and publish `receipt` as `name` in a new output directory as soon as the
    directory exists, whenever the proof calls `save`, and once the sandbox is gone, with `ok` or the failure."""

    def save():
        publish(args.out / name, receipt)

    box, created = None, False
    try:
        with interrupts:
            args.out.mkdir(mode=0o700)
            created = True
            save()
        with scratch_dir() as temp, Sandbox(temp, args.out) as box:
            proof(box, args.viewer.resolve(strict=True), args.easld.resolve(strict=True), receipt, save)
        # A print that fails or is interrupted fails the proof, so `ok` is true only once PASS is out.
        say(f"PASS: {done} in {args.out}")
        receipt["ok"] = True
        with interrupts:
            save()
            interrupts.commit()
    except BaseException as error:
        if not created:
            raise
        # A signal cannot interrupt this handler: the error it handles already stops the proof.
        expected = isinstance(error, (AssertionError, OSError, ValueError, subprocess.SubprocessError,
                                      KeyboardInterrupt))
        failure = str(error) if expected else f"{type(error).__name__}: {error}"
        receipt.update(ok=False, failure=box.normalize(failure) if box else failure)
        save()
        if expected:
            raise SystemExit(receipt["failure"]) from None
        raise


def main():
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        run()
    finally:
        # Whether the proof passed or an error is leaving it, the exit handler removes the scratch directories that are
        # left, and no signal may cut that short, so none raises from here on. This still runs while an error is handled.
        interrupts.commit()


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--capture-set", action="store_true", help="capture six comparison screens instead of replaying")
    modes.add_argument("--drawer", action="store_true", help="replay the Needs-you drawer journey instead")
    modes.add_argument("--perf", action="store_true", help="measure a 600-object pan and zoom against its budget")
    modes.add_argument("--ssh", action="store_true", help="open the board with --ssh through a fake ssh relay instead")
    args = parser.parse_args()
    for flag in ("viewer", "easld", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    isolate()
    if args.capture_set:
        run_capture_set(args)
        return
    if args.perf:
        record(args, prove_perf, "600-object pan and zoom budget", {"ok": False}, "manifest.json")
        return
    proof, done = ((prove_drawer, "Needs-you drawer journey") if args.drawer
                   else (prove_ssh, "ssh relay journey") if args.ssh
                   else (prove, "native X11 screenshots and API receipt"))
    record(args, proof, done, {"ok": False, "frames": {}, "viewers": {}, "timing": {
        "first_verified_capture_ms": "viewer launch or input dispatch to first matching X11 window capture; includes capture and retry overhead",
        "viewer_board_get_ms": "viewer diagnostic for reading and decoding board.get",
        "before_board_get_ms / after_board_get_ms": "independent Unix socket round trip to board.get",
    }}, "receipt.json")


if __name__ == "__main__":
    main()
