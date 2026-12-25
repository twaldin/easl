#!/usr/bin/env python3
"""Replay the viewer against a synthetic easld board in a private Xvfb."""

import argparse
import atexit
import base64
from contextlib import ExitStack, contextmanager
import ctypes
import fcntl
import hashlib
from io import BytesIO
from itertools import count, groupby
import json
import math
import os
from pathlib import Path
import random
import re
import shlex
import select
import shutil
import signal
import socket
from socketserver import BaseRequestHandler, ThreadingUnixStreamServer
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace

from PIL import Image, ImageChops, ImageDraw


REVISION = 19
DPI = 96
STAMP = "2025-10-09T08:53:20Z"
MISSING_BOARD = "brd_00000000000000000000"
# The default theme's colors, by their names in src/palette.rs.
THEME = {name: tuple(bytes.fromhex(color)) for name, color in re.findall(
    r'= "(\w+)", 0x([0-9a-f]{6}),', (Path(__file__).parent.parent / "src/palette.rs").read_text())}
# The ones that the checks sample: "edge" is the hairline of a group or a titled tile, "outline" the edge of a tile
# without its title or a shape's bounds, and "focus" the highlighted drawer row.
COLORS = {name: THEME[slot] for name, slot in dict(
    background="board", group="panel", body="tile", header="header", edge="hairline", selected="accent",
    error="errorSurface", outline="outline", ink="ink", stale="warning", panel="panel", floating="floating",
    raised="raised", focus="highlight", ring="focusRing", reveal="reveal", diff_added="addedSurface",
    diff_removed="removedSurface",
).items()}
# A revealed tile's color is laid over its header at 30%.
COLORS["reveal_header"] = tuple(round(a + .3 * (b - a)) for a, b in zip(COLORS["header"], COLORS["reveal"]))


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def card(id, object_type, frame, z, rev, **props):
    return dict(id=id, type=object_type, frame=dict(zip("xywh", frame)), z=z, rev=rev, props=props)


# easld takes a note with empty Markdown, as the viewer saves one with only a title, only as a remote window's edit, and
# refuses it from scripts and agents. A proof's setup note left blank on purpose goes as this window's edit.
SETUP_VIEWER = "vw_proof_setup"
SETUP_STEPS = count(1)


def setup_scope(kind, props):
    """`props` for a setup `object.create` of `kind`, and the params that scope it: a note given no Markdown is blank on
    purpose, so it goes with empty Markdown as a remote window's edit, which places it as the request says."""
    if kind != "note" or "markdown" in props:
        return props, {}
    return dict(props, markdown=""), dict(viewer=SETUP_VIEWER, step=next(SETUP_STEPS))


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


def config_dir(path):
    """The viewer's config directory at `path`, with the look that the proofs measure: text in the system's fonts,
    the prompt bar always below the board, and the footer with every menu. The viewer serves no agents, which takes a
    connection of its own for each board, so that the proofs count only the board's: `prove_client_link_x11.py` proves
    that link."""
    path.mkdir(parents=True)
    save_json(path / "settings.json", dict(uiFont=".SystemUIFont", monoFont="DejaVu Sans Mono", promptBar="always",
                                           footer="full", serveAgents=False))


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


SCRATCH_PREFIX = "easl-viewer-proof-"
# The longest path of a socket that a proof binds or easld serves, after the parent of the scratch directory, which
# mkdtemp names with 8 random characters: the --answer journey's host under its --ssh home.
LONGEST_SOCKET = f"/{SCRATCH_PREFIX}XXXXXXXX/answers-remote/.local/state/easl/easl.sock"
# A Unix socket's path holds at most 107 bytes before its terminating NUL, and easld's Go runtime takes no more.
SOCKET_PATH_MAX = 107


@contextmanager
def scratch_dir(parent):
    """A new private directory in `parent`, removed with its contents when the block ends, or else when the proof
    exits. A signal waits while the directory is made, so that it is on the list from the moment it exists. The one
    signal that stops the proof can interrupt only one of the two removals, so the other still runs."""
    with interrupts:
        path = Path(tempfile.mkdtemp(prefix=SCRATCH_PREFIX, dir=parent))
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


def board_id(root):
    """The ID that easld gives the board of `root`, a directory outside git."""
    return "brd_" + hashlib.sha256(os.fsencode(root)).hexdigest()[:20]


def seed(home, root, cards=CARDS, *, stored_root=None):
    board = board_id(root)
    boards = home / "boards"
    boards.mkdir(exist_ok=True)
    objects = [dict(o, createdAt=STAMP, updatedAt=STAMP, createdBy={"kind": "user"}) for o in cards]
    save_json(boards / f"{board}.json", dict(format=3, id=board, root=stored_root or str(root),
                                            revision=REVISION, objects=objects))
    return board


def reply_to(path, method, **params):
    """The host's reply to one request, or None if it ended the connection without one."""
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(path))
        client.sendall(json.dumps(dict(id=method, method=method, params=params)).encode() + b"\n")
        with client.makefile("rb") as wire:
            # Room for a note of the 1 MiB that a note holds, as JSON escapes it, in its reply.
            line = wire.readline(8 << 20)
    if not line:
        return None
    require(line.endswith(b"\n"), f"{method}: missing complete NDJSON reply")
    reply = json.loads(line)
    require(reply.get("id") == method, f"{method}: wrong reply ID")
    return reply


def rpc(path, method, *, error=None, **params):
    reply = reply_to(path, method, **params)
    require(reply is not None, f"{method}: the host ended the connection without a reply")
    if error is not None:
        require(reply.get("ok") is False and reply["error"]["code"] == error, f"{method}: {reply}")
        return
    require(reply.get("ok") is True, f"{method}: {reply}")
    return reply["result"]


def object_on(path, board, id):
    """Object `id` as open board `board` holds it, from its board.get: an object.get of the ID could name another
    board's."""
    objects = [o for o in rpc(path, "board.get", board=board)["objects"] if o["id"] == id]
    require(len(objects) == 1, f"board {board} holds {len(objects)} objects {id}")
    return objects[0]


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


def until(label, proc, probe, timeout=10, interval=0.08):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        require(proc.poll() is None, f"{label}: process exited with {proc.returncode}")
        try:
            return probe()
        except AssertionError as error:
            last = str(error)
            time.sleep(interval)
    raise AssertionError(f"{label}: {last}")


class Sandbox:
    def __init__(self, scratch, out):
        self.scratch, self.out = scratch, out
        self.home, self.cwd = scratch / "home", scratch / "cwd"
        runtime = scratch / "runtime"
        for path in (self.home, self.cwd, runtime):
            path.mkdir(mode=0o700)
        config_dir(self.home / ".config/easl-desktop")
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
    def daemon(self, name, easld, endpoint, *, trace_host_reads=False):
        env = dict(self.env, EASL_HOME=str(self.home))
        if trace_host_reads:
            env["EASL_DEV_HOST_READ_TRACE"] = "1"
        with self.child(name, easld, "--home", self.home, "--socket", endpoint,
                        "--own-terminals=false", "--zmx", self.home / "disabled-zmx", env=env) as (proc, log):
            def serving():
                require(endpoint.is_socket() and "easld: serving " in log.read_text(), "daemon socket not ready")

            until("daemon startup", proc, serving)
            yield proc

    def x11(self, stack, screen=(1280, 880), *, name="xvfb", options=()):
        server_auth, client_auth = (self.scratch / f"{name}-{side}.auth" for side in ("server", "client"))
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
                stack.enter_context(self.child(name, "Xvfb", "-displayfd", str(write_fd),
                                               "-screen", "0", "{}x{}x24".format(*screen), "-dpi", str(DPI), "-noreset",
                                               "-nolisten", "unix", "-nolisten", "tcp", "-auth", server_auth, *options,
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
        result = self.sandbox.run("xdotool", *map(str, args), env=self.env)
        if result.returncode:
            # Its stderr says why, as when the display is gone.
            raise subprocess.SubprocessError(f"xdotool {' '.join(map(str, args))} exited {result.returncode}: "
                                             f"{result.stderr.decode(errors='replace').strip()}")
        return result.stdout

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


def shaded(rgb, color):
    """Whether `rgb` is `color`, or `color` under the shadow of what floats beside it."""
    light = sum(rgb) / sum(COLORS[color])
    return .4 <= light <= 1.02 and max(abs(a - b * light) for a, b in zip(rgb, COLORS[color])) <= 4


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
# ground there. Without titles, below BODY_ZOOM, the edge is all that shows a tile is there to select.
OVERVIEW_EDGES = {
    "back's top edge over the group": ((300, 136), (0, -1), "group"),
    "front's left edge over the back tile": ((344, 300), (-1, 0), "body"),
}


def scene(zoom, anchor=(0, 0), pan=(0, 0), selected=False):
    def project(x, y):
        return tuple(a + (v + o - a) * zoom + d for a, v, o, d in zip(anchor, (x, y), (68, 0), pan))

    def check(image):
        detail = zoom >= BODY_ZOOM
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
    image = None

    def probe():
        nonlocal image
        image = window.capture()
        return check(image)

    try:
        observations = until(name, window.process, probe)
    except AssertionError:
        if image is not None:
            image.save(window.sandbox.out / f"{name}-failed.png")
        raise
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
        round(center[1] + (350 - center[1]) * .25), "click", 1)
    act("07-clear-selection", scene(.25, center), "key", "Escape")
    act("08-restore-100", scene(1, center), "key", "4")
    pointer = (156, 520)
    act("09-modified-scroll-off-center", scene(.5, pointer), "mousemove", "--window", window.id, *pointer,
        "keydown", "Control_L", "click", "--repeat", 3, 5, "keyup", "Control_L")
    act("10-modified-scroll-return", scene(1, pointer), "keydown", "Control_L", "click", "--repeat", 3, 4, "keyup", "Control_L")
    time.sleep(SETTLE_S)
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
        top, bottom = board_room(window)
        require(0 < scale < .1 and 18000 * scale <= bottom - top - 48, "wide test geometry")
        center_x, center_y = window.width / 2, (top + bottom) / 2
        left = (round(center_x - 14400 * scale), round(center_y - 8400 * scale))
        right = (round(center_x + 14400 * scale), round(center_y + 8400 * scale))

        def pixels(samples, zoom):
            def check(image):
                for (x, y), color in samples:
                    rgb = image.getpixel((x, y))
                    require(match(rgb, color), f"wide fit at {(x, y)}: got {rgb}, expected {color}")
                return dict(zoom=zoom, samples=samples)
            return check

        # The notes are too far from each other to be one piece of work: the board opens on one, close enough to read.
        frame(window, receipt, "19-wide-open", pixels([((round(center_x), round(center_y)), "body")], .75), started)
        # Home shows all of that one, and from there all of the board.
        one = (bottom - top - 48) / 1200
        beside = [((round(center_x + side * (600 * one + reach)), round(center_y)), color)
                  for side in (-1, 1) for reach, color in ((-12, "body"), (12, "background"))]
        started = time.monotonic()
        window.xdo("key", "Home")
        frame(window, receipt, "19a-wide-home-on-one", pixels(beside, one), started)
        fitted = [(left, "body"), (right, "body"), ((12, left[1]), "background")]
        started = time.monotonic()
        window.xdo("key", "Home")
        frame(window, receipt, "19b-wide-home-on-all", pixels(fitted, scale), started)
        started = time.monotonic()
        window.xdo("mousemove", "--window", window.id, *left, "keydown", "Control_L",
                   "click", 5, "keyup", "Control_L")
        window.drag((480, 308), (480, 352))
        moved = [((x, y + 44), "body") for x, y in (left, right)] + [(left, "background")]
        frame(window, receipt, "20-wide-wheel-out-then-pan", pixels(moved, scale), started)
        started = time.monotonic()
        window.xdo("key", "--delay", 100, "Home", "Home")
        frame(window, receipt, "21-wide-home", pixels(fitted, scale), started)
        started = time.monotonic()
        window.xdo("mousemove", "--window", window.id, *left, "keydown", "Control_L",
                   "click", "--repeat", 3, 4, "keyup", "Control_L")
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


# A tile header's height in src/viewer.rs at 100%, and PREVIEW_HEIGHT there: the least height that holds the header and
# the whole preview line inside the tile's 1 px edge. Both scale with the board from BODY_ZOOM, below which a tile shows
# neither its header nor its body.
TILE_HEADER = 26
PREVIEW_HEIGHT = 50
BODY_ZOOM = .35
# How far down the board the toolbar reaches, as `toolbar_bottom` in src/drawing_toolbar.rs has it, and how much of its
# bottom the Prompt takes, as `dock_height` in src/composer.rs has it.
TOOLBAR_BOTTOM, PROMPT_DOCK = 50, 50


def board_room(window):
    """The top and the bottom of the part of the board that neither the toolbar nor the Prompt is over: the viewer fits
    a board into that, on open and on Home."""
    return TOOLBAR_BOTTOM, window.canvas_height - PROMPT_DOCK


def prove_preview_cutoff(box, display, viewer, endpoint, receipt):
    """At 100% and at 50%, a tile of the least height that has room at 50% shows all of the preview a tall tile shows, and
    one a unit too short at 100% shows none of it."""
    root = box.scratch / "cutoff"
    root.mkdir()
    # A tall tile, one at the cutoff, and one under it. The board fits at 100%, and its even size and positions keep
    # every edge and line on a whole pixel at both zooms.
    # A tile's two edges are 1 px at every zoom, so at 50% they take 2 board units more than at 100%.
    least = PREVIEW_HEIGHT + 2
    frames = {
        "tall": (0, 0, 200, 120),
        "cutoff": (0, 140, 200, least),
        "under": (0, 210, 200, PREVIEW_HEIGHT - 1),
    }
    cards = [card(f"obj_{role}", "note", bounds, index + 1, 1, title=role.title(), markdown="gypqjy Alpha")
             for index, (role, bounds) in enumerate(frames.items())]
    # Under its header a tile shows whole rows of body text: one 34 + 16 × k px tall shows k rows of a six-line note, and
    # one 1 px shorter shows k - 1.
    rows = {"tall": (480, 0, 200, 140), "three": (480, 160, 200, 82), "under": (480, 263, 200, 81)}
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
                x, y, w, h = (round(v * scale + d) for v, d in zip(frames[role], (dx, dy, 0, 0)))
                return image.crop((x + 9, y + 1 + round(TILE_HEADER * scale), x + w - 9, y + h - 1))

            def ink_rows(crop):
                return [row for row in range(crop.height)
                        if any(not match(crop.getpixel((col, row)), "body") for col in range(crop.width))]

            def check(image):
                tall, cutoff, under = (preview(image, role) for role in ("tall", "cutoff", "under"))
                rows = ink_rows(tall)
                require(len(rows) >= 8 * scale, f"{scale:g}x: the tall tile shows no preview: ink rows {rows}")
                require(rows[-1] < cutoff.height,
                        f"{scale:g}x: the tall tile's preview reaches row {rows[-1]} under its header, past the "
                        f"{cutoff.height} rows inside a tile {least} tall")
                require(ImageChops.difference(tall.crop((0, 0, *cutoff.size)), cutoff).getbbox() is None,
                        f"{scale:g}x: a tile {least} tall shows less of its preview than a tall tile")
                cut = ink_rows(under)
                require(not cut, f"{scale:g}x: a tile {PREVIEW_HEIGHT - 1} tall shows {len(cut)} of the preview's "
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

        camera = layout.opens(window)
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
HEAD_LENGTH, HEAD_ZOOM, CAPTION_SEGMENT, CAPTION_HEIGHT, CAPTION_CLEARANCE = 12, .25, 48, 20, 6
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


def corner_bleed(image, frame, radius):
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
                chip = chip_box(points, captions[id]) if captions[id] and zoom >= BODY_ZOOM else None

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
            detail = zoom >= BODY_ZOOM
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
            # takes one row, and leaves the second row to the next line. The rows are the same at every zoom that shows
            # them. A tile without its title, under BODY_ZOOM or 64 board units wide, as `titled` in src/viewer.rs has
            # it, is plain.
            pad, header = round(8 * zoom), round(TILE_HEADER * zoom)
            for id, lines in (("obj_left", 5), ("obj_right", 99), ("obj_code", 3), ("obj_ask", 2), ("obj_narrow", 2)):
                x, y, w, h = tile(id)
                if not detail or frames[id][2] < 64:
                    if not all(match(image.getpixel((i, j)), "body") for i in range(x + 10, x + w - 10)
                               for j in range(y + 2, y + h - 2)):
                        problems.append(f"{id}: a tile at {zoom:g}x is not plain")
                    continue
                rows = max(1, int((h - 2 - 32 * zoom) // (ROW_HEIGHT * zoom)))
                filled, gap = body_slots(image.crop((x + 1 + pad, y + 1 + header, x + w - 1 - pad, y + h - 1)), zoom)
                if filled != set(range(min(lines, rows))) or gap:
                    problems.append(f"{id}: body rows {sorted(filled)} with ink in the gap at {gap}, not the first "
                                    f"{min(lines, rows)} of {rows} rows")
                for side, strip in (("left", (x + 1, y + 1 + header, x + pad, y + h - 1 - pad)),
                                    ("right", (x + w - pad, y + 1 + header, x + w - 1, y + h - 1 - pad))):
                    if any(not match(pixel, "body") for pixel in image.crop(strip).getdata()):
                        problems.append(f"{id}: text reaches the {side} padding")
                if bleed := corner_bleed(image, (x, y, x + w, y + h), pad):
                    problems.append(f"{id}: {len(bleed)} pixels past a rounded corner, such as {bleed[:3]}")
                seen[id] = dict(rows=rows, filled=sorted(filled))
            require(not problems, f"{zoom:g}x: " + "; ".join(problems))
            return dict(zoom=zoom, seen=seen)

        return check

    started = time.monotonic()
    with box.child("fidelity", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
        window = Window(box, display, proc)
        camera = layout.opens(window)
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
        camera = layout.opens(window)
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
            cards.append(card(f"obj_note_{x}_{index}", "note", (x, 0, 200, 100), z, 1, title="Note", markdown=""))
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
            camera = layout.opens(window)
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
    """Forward the viewer's NDJSON unchanged, except for one gated reply, labeled negative events, and the host's lines
    held back in order while `hold_downstream` lasts."""

    def __init__(self, path, upstream):
        self.path, self.upstream = path, upstream
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.trace = []
        self.connection = 0
        self.client = None
        self.armed = None
        self.held = None
        self.muted = False
        # The host is down: each connection ends as it starts.
        self.away = False
        # The host's lines for the viewer, in order, while they are held back; None while they go at once.
        self.delayed = None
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
                        if self.away:
                            continue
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

    def relay(self, client, upstream, *, before_request=None):
        buffers = {client: bytearray(), upstream: bytearray()}
        pending = {}
        while not self.stop.is_set():
            for source in select.select([upstream, client], [], [], 0.08)[0]:
                try:
                    chunk = source.recv(65536)
                except ConnectionResetError:
                    # The viewer quit with bytes left to read.
                    if source is upstream:
                        raise
                    return
                if not chunk:
                    return
                buf = buffers[source]
                buf.extend(chunk)
                while (end := buf.find(b"\n")) != -1:
                    line = bytes(buf[:end + 1])
                    del buf[:end + 1]
                    payload = json.loads(line)
                    if source is client and before_request is not None:
                        before_request(payload)
                    with self.lock:
                        if source is client:
                            pending[payload["id"]] = payload["method"]
                            self.trace.append((self.connection, "request", payload))
                            upstream.sendall(line)
                        elif "event" in payload:
                            if self.muted:
                                self.trace.append((self.connection, "muted-event", payload))
                            else:
                                self.deliver(client, line, "event", payload)
                        else:
                            method = pending.pop(payload["id"])
                            if method == self.armed:
                                self.armed = None
                                self.held = (line, payload)
                                self.trace.append((self.connection, "held", payload))
                            else:
                                self.deliver(client, line, "reply", payload)

    def deliver(self, client, line, kind, payload):
        """Send the host's `line` on to the viewer, or hold it back after those held already. The caller holds the
        lock."""
        if self.delayed is not None:
            self.delayed.append((line, kind, payload))
            return
        try:
            client.sendall(line)
        except BrokenPipeError:
            # The viewer quit with this on its way; the relay reads the end of its connection next.
            return
        self.trace.append((self.connection, kind, payload))

    def records(self):
        with self.lock:
            require(self.failure is None, f"private forwarder: {self.failure}")
            return self.trace[:]

    def gate_next_reply(self, method="board.get"):
        """Hold back the host's next reply to `method`, a snapshot unless said otherwise, until `release`."""
        with self.lock:
            require(self.armed is None and self.held is None, "reply gate already in use")
            self.armed = method

    def release(self):
        with self.lock:
            require(self.held is not None, "no actual host reply to release")
            line, payload = self.held
            self.client.sendall(line)
            self.trace.append((self.connection, "reply", payload))
            self.held = None

    def mute_events(self, muted):
        """Keep the host's events from the viewer, which then shows a board the host has since changed."""
        with self.lock:
            self.muted = muted

    def hold_downstream(self):
        """Hold back everything the host says to the viewer, in order, and nothing the viewer says to the host."""
        with self.lock:
            require(self.delayed is None, "the host's lines are already held back")
            self.delayed = []

    def downstream_held(self):
        """What the host has said to the viewer since `hold_downstream`, held back: each line's kind and payload, in
        order."""
        with self.lock:
            require(self.delayed is not None, "the host's lines are not held back")
            return [(kind, payload) for _, kind, payload in self.delayed]

    def release_downstream(self):
        """Send on what the host said to the viewer meanwhile, in the order it said it, and return each event's name,
        or `reply`."""
        with self.lock:
            require(self.delayed is not None and self.client is not None, "nothing held back to send on")
            delayed, self.delayed = self.delayed, None
            for line, kind, payload in delayed:
                self.client.sendall(line)
                self.trace.append((self.connection, kind, payload))
            return [payload["event"] if kind == "event" else kind for _, kind, payload in delayed]

    def disconnect(self, away=False):
        """End the viewer's connection from the host's side, and with `away` each one it makes until `back`, since the
        viewer connects again by itself."""
        with self.lock:
            require(self.client is not None, "no viewer connection to end")
            self.away = away
            self.client.shutdown(socket.SHUT_RDWR)

    def back(self):
        with self.lock:
            self.away = False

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


def scoped(request, board):
    """Whether `request` is scoped as the viewer scopes what it sends for the board it follows: its one subscription
    takes the whole host's events, which it filters itself, and each read and answer names `board`."""
    params = request["params"]
    if request["method"] == "events.subscribe":
        return "board" not in params
    return params.get("board") == board


def prove_live(box, display, viewer, easld, endpoint, daemon, manifest, receipt):
    board, root = manifest["board"], manifest["root"]
    proxy = box.scratch / "viewer.sock"
    stats = receipt["viewers"]["live"] = {}
    live = receipt["live"] = {"revisions": {"initial": manifest["revision"]}}
    events = {"object.created", "object.updated", "object.deleted", "board.closed", "board.opened", "client.changed",
              "composer.returned", "composer.submitted"}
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
                    side_y = mid_y + 8 / zoom
                    bottom_x = mid_x + 8 / zoom
                    step = 1 if zoom == 1 else 4
                    # At 100% the border samples land on the tile's 1 px edge, and at 50% inside it.
                    border = "selected" if selected else "edge" if step == 1 else "body"
                    points.extend([
                        ((x - step, side_y), "background"), ((x + step - 1, side_y), border),
                        ((mid_x, tile_y + height - 12), "body"), ((x + width - step, side_y), border),
                        ((x + width + step - 1, side_y), "background"),
                        ((bottom_x, tile_y + height + step - 1), "background"),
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
        wire.gate_next_reply()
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
        window.xdo("type", "--clearmodifiers", "--delay", 4, "fuzzy ducks")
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
        window.xdo("type", "--clearmodifiers", "--delay", 4, "fuzzy ducks")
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
            require(restored["opening"] and restored["opening"] != manifest["opening"],
                    "restarted daemon reused a board opening")
            require(restored == dict(manifest, opening=restored["opening"]),
                    "restarted daemon did not load the older fixture")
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
            require(method in {"events.subscribe", "board.get"} and scoped(request, board),
                    f"viewer sent an unauthorized or non-explicit request: {request}")
            if method == "events.subscribe":
                require(set(params) == {"events"} and len(params["events"]) == len(events) and
                        set(params["events"]) == events, "viewer did not subscribe to exactly the live board events")
            else:
                require(set(params) == {"board", "viewer"} and params["board"] == board
                        and params["viewer"].startswith("vw_"), "board.get did not name the board and viewer")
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
        require(all(connection == 1 for connection, _ in host_events), "host subscription delivered unexpected events")
        # The one subscription hears the whole host: the other board's opening and note reach the viewer too, which
        # reads nothing for them.
        require([(payload["event"], payload["board"]) for _, payload in host_events] == [
            ("object.created", board), *([("object.updated", board)] * 7), ("object.deleted", board),
            ("board.opened", other), ("object.created", other), ("board.closed", board), ("board.opened", board),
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
        _, display = software_display(box, stack, screen=(round(960 * max(DEVICE_SCALES)),
                                                          round(660 * max(DEVICE_SCALES))))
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
                require(scoped(payload, board), "viewer request was not scoped to the synthetic board")
                requests.append((link, payload["method"]))
        require(requests == [(1, "events.subscribe"), (1, "board.get"), (1, "board.get"),
                             (2, "events.subscribe"), (2, "board.get")],
                "expected only explicit read-only traffic on the original subscription and manual retry")
        require(not any((box.home / "zmx").glob("*")), "capture created terminal session files")
    require(result["executable_sha256"] == {"easl-desktop": sha256(viewer), "easld": sha256(easld)},
            "a supplied executable changed during capture")
    return result


def software_display(box, stack, screen=(1280, 880), **xvfb):
    """A private display with software rendering, and the viewer's environment on it. `xvfb` names its Xvfb and adds
    to its options ([`Sandbox.x11`])."""
    display = dict(box.x11(stack, screen, **xvfb), LIBGL_ALWAYS_SOFTWARE="1")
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
    ask("obj_merge", (600, 700, 460, 324), "Merge #31 before the perf lane lands on main?",
        [("yes", "Yes, merge it now while every check is green and the diff is small",
          "Every check passed on the last full run of the suite"), ("no", "No", None)], "yes",
        asker={"name": "Reviewer"}, expiresAt="2999-01-01T00:00:00.125-05:30",
        context=[{"path": "ignored", "lines": {"start": 4, "end": 2}}, *DRAWER_CONTEXT]),
    *(ask(f"obj_later_{n}", (600 * (n % 2), 1100 + 300 * n, 460, 194), f"Later question {n}?",
          [("ok", "Okay", None)], asker={"name": "Queue"}) for n in range(1, 7)),
]
# What the highlighted question must show: per option, whether it is recommended and says why.
DRAWER_DETAIL = {
    "obj_ship": [(True, True), (False, True), (False, False)],
    "obj_badge": [(False, False), (True, False)],
    "obj_archive": [(False, False)],
    "obj_merge": [(True, True), (False, False)],
    "later": [(False, False)],
}
# How wide the work panel is, from src/work_panel.rs, and the mark of a row whose question waits for the user.
WORK_WIDTH = 380
QUESTION_MARK = THEME["ask"]


def ends_with_ellipsis(image, bounds):
    ink = image.crop(bounds)
    columns = [{y for y in range(ink.height) if min(ink.getpixel((x, y))) >= 105}
               for x in range(ink.width)]
    marks = [set().union(*rows) for inked, rows in groupby(columns, bool) if inked]
    if len(marks) < 3:
        return False
    dots = set.union(*marks[-3:])
    return max(dots) - min(dots) <= 2


def drawer_left(window):
    return max(0, window.width - WORK_WIDTH)


def runs(values, wanted, least=1):
    """The runs of at least `least` in a row of `values` that are `wanted`, as (first, end)."""
    found, start = [], None
    for at, value in enumerate((*values, None)):
        if value is not None and wanted(value):
            start = at if start is None else start
        elif start is not None:
            if at - start >= least:
                found.append((start, at))
            start = None
    return found


def drawer_state(window, image):
    """The questions that the work panel lists, top to bottom as drawn, and what it shows of the highlighted one, which
    is a card; None when the panel is closed."""
    width, bottom, left = window.width, window.canvas_height, drawer_left(window)

    def column(x, top=0, end=bottom):
        return [image.getpixel((x, y)) for y in range(top, end)]

    if not all(match(image.getpixel((left + 3, y)), "panel") for y in range(0, bottom, 10)):
        return None
    for x in range(width - 6, width):
        require(all(match(rgb, "panel") for rgb in column(x)), f"panel content past its right margin at x={x}")
    # Every other question has a round mark, beside its first line of two. The Prompt's shadow can be on it.
    rows = [((y0 + y1) // 2 - 14, (y0 + y1) // 2 + 29, False)
            for y0, y1 in runs(column(left + 19), lambda rgb: max(map(abs, map(int.__sub__, rgb, QUESTION_MARK))) <= 12, 5)]
    cards = runs(column(left + 12), lambda rgb: match(rgb, "body"), 60)
    require(len(cards) == 1, f"expected one highlighted question, got {cards} beside {rows}")
    [(top, end)] = cards
    for x in (*range(left + 9, left + 17), *range(width - 16, width - 8)):
        require(all(match(rgb, "body") for rgb in column(x, top + 6, end - 6)),
                f"the highlighted question spills into its padding at x={x}")
    rows = sorted([*rows, (top, end, True)])
    x0, x1 = left + 18, width - 17
    # Its parts are as wide as the card, but for the context's chips, which are lower than an option.
    raised = [(top + y0, top + y1) for y0, y1 in runs(
        column(x0 + 4, top, end), lambda rgb: match(rgb, "raised") or match(rgb, "focus"), 16)]
    # An open question ends with its note, muted until there is one and ringed while keys type into it, and its buttons.
    fields = [(top + y0, top + y1) for y0, y1 in runs(column(x0 + 4, top, end), lambda rgb: match(rgb, "panel"), 24)]
    note = None
    if fields:
        [(y0, y1)] = fields
        text = (x0 + 8, y0 + 2, x1 - 8, y1 - 2)
        note = dict(top=y0, bottom=y1, ring=match(image.getpixel((x0, (y0 + y1) // 2)), "ring"),
                    ink=sum(min(rgb) >= 0xc0 for rgb in image.crop(text).getdata()),
                    placeholder=bright_pixels(image, text))
    options, chips = [], []
    for y0, y1 in raised:
        if y1 - y0 < 28:
            for start, stop in runs([image.getpixel((x, y0 + 3)) for x in range(x0, x1)],
                                    lambda rgb: match(rgb, "raised") or match(rgb, "focus"), 16):
                bounds = (x0 + start + 20, y0, x0 + stop - 4, y1)
                ink = list(image.crop(bounds).getdata())
                chips.append(dict(click=[(bounds[0] + bounds[2]) // 2, (y0 + y1) // 2], bounds=list(bounds),
                                  ink=sum(min(rgb) >= 125 for rgb in ink), live=sum(min(rgb) >= 0xc0 for rgb in ink)))
            continue
        # The option's text lines, right of its key: its label (with any Recommended after it), then its reason.
        plain = image.getpixel((x0 + 4, y0 + 8))
        text_x = x0 + 34
        lines = [[y0 + 2 + a, y0 + 2 + b] for a, b in runs(
            [any(image.getpixel((x, y)) != plain for x in range(text_x, x1 - 4)) for y in range(y0 + 2, y1 - 2)], bool)]
        label = lines[0] if lines else [y0, y0]
        badge = [x for y in range(*label) for x in range(text_x, x1) if match(image.getpixel((x, y)), "selected")]
        badge_x = min(badge, default=x1)
        accent = sum(match(rgb, "selected") for rgb in image.crop((text_x, y0, x1, y1)).getdata())
        options.append(dict(
            top=y0, bottom=y1, picked=match(image.getpixel((x0, (y0 + y1) // 2)), "ink"), recommended=accent >= 10,
            lines=lines, label_ink=bright_pixels(image, (text_x, label[0], badge_x - 4, label[1])),
            why_ink=bright_pixels(image, (text_x, lines[1][0], x1 - 4, lines[1][1])) if len(lines) > 1 else 0))
    first = min([box["top"] if "top" in box else box["bounds"][1] for box in [*options, *chips, *([note] if note else [])]],
                default=end)
    question = (x0, top + 26, x1, first - 4)
    require(bright_pixels(image, question) >= 10, "highlighted question has no text")
    return dict(rows=[[top, end] for top, end, _ in rows], focused=[card for *_, card in rows].index(True),
                question=list(question), options=options, note=note, context=chips)


def canvas_outline(image, width, height):
    """What the selection's ring bounds. An option's Recommended has its color too, but no stroke as long as a side."""
    region = image.crop((0, 0, width, height))
    mask = Image.new("L", region.size)
    # The shadow of the toolbar or the Prompt can darken a part of it.
    for shade in range(100, 68, -3):
        accent = Image.new("RGB", region.size, tuple(round(v * shade / 100) for v in COLORS["selected"]))
        near = ImageChops.difference(region, accent).convert("L").point(lambda v: 255 if v <= 4 else 0)
        mask = ImageChops.lighter(mask, near)
    sides = []
    for dx, dy in ((1, 0), (0, 1)):
        ends = mask
        for step in (1, 2, 4, 4):
            ends = ImageChops.darker(ends, ImageChops.offset(ends, dx * step, dy * step))
        # Each end of a stroke of 12 px that is left began 11 px before.
        if box := ends.getbbox():
            sides.append((max(0, box[0] - 11 * dx), max(0, box[1] - 11 * dy), box[2], box[3]))
    if not sides:
        return None
    return tuple(fn(side[i] for side in sides) for i, fn in enumerate((min, min, max, max)))


def view_menu_rows(window, image):
    left = min(140, max(8, window.width - 340 - 8))
    bottom = window.canvas_height - 5
    top = bottom - 4
    require(match(image.getpixel((left + 3, top)), "floating"), "the View menu is closed")
    while top > 0 and match(image.getpixel((left + 3, top - 1)), "floating"):
        top -= 1
    bands = []
    for y in range(top, bottom):
        if bright_pixels(image, (left + 12, y, left + 128, y + 1)) >= 3:
            if not bands or y - bands[-1][1] > 4:
                bands.append([y, y])
            else:
                bands[-1][1] = y
    return [round((start + end) / 2) for start, end in bands]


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
# too short for a whole corner below its header, and its body tile holds DEVICE_BODY_ROWS rows, fewer than the 16
# lines of its body, one of them long enough to wrap. Ink strokes of five points and of one lie right of the body tile.
DEVICE_BODY = "\n".join(["first line of the body", "second line", "a third line that is long enough to wrap around "
                         "the side of the tile once", "fourth", "fifth line", "sixth", "seventh line", "eighth",
                         "ninth line", "tenth", "eleventh line", "twelfth", "thirteenth line", "fourteenth",
                         "fifteenth line", "sixteenth"])
DEVICE_BODY_ROWS = 10
DEVICE_CARDS = [
    *(card(f"obj_edge{n}", "note", (221 * n, n, 200 + n, 100 + n), n + 1, 1, title=f"Edge {n}", markdown="")
      for n in range(4)),
    card("obj_rect", "shape", (0, 160, 200, 100), 5, 1, kind="rect"),
    card("obj_arrow", "arrow", (240, 160, 203, 103), 6, 1,
         **{"from": dict(point=[240, 160]), "to": dict(point=[443, 263])}),
    card("obj_short", "note", (480, 160, 200, 30), 7, 1, title="Short", markdown=""),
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
                x, y, w, h = frame
                point = math.floor((x + w / 2) * scale), math.floor((y + h / 3) * scale)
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

            # Selecting a tile adds only the ring and handles. Its text and rounded corners stay in place.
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
                centers = [(round((x + w * i / 2) * scale), round((y + h * j / 2) * scale))
                           for i in range(3) for j in range(3) if (i, j) != (1, 1)]
                reach = math.ceil(4 * scale) + 1
                for center in centers:
                    rgb = picked.getpixel(center)
                    corner_handle = center[0] in (centers[0][0], centers[-1][0]) and center[1] in (centers[0][1], centers[-1][1])
                    if corner_handle and min(rgb) < 250:
                        problems.append(f"{scale:g}x: expected a white resize handle at {center}, got {rgb}")
                for crop in ((left + corner, top, right - corner, bottom), (left, top + corner, right, bottom - corner)):
                    difference = ImageChops.difference(picked.crop(crop), plain.crop(crop))
                    mask = ImageDraw.Draw(difference)
                    for cx, cy in centers:
                        dx, dy = cx - crop[0], cy - crop[1]
                        mask.rectangle((dx - reach, dy - reach, dx + reach, dy + reach), fill=0)
                    if moved := difference.getbbox():
                        problems.append(f"{scale:g}x: selecting the body tile changed pixels away from the handles, "
                                        f"at {moved} in {crop}")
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
                               and not match(image.getpixel((i, j)), "background")
                               and not (label == "selected" and any(abs(i - cx) <= reach and abs(j - cy) <= reach
                                                                    for cx, cy in centers))]
                    if outside:
                        problems.append(f"{scale:g}x: the {label} body tile paints {len(outside)} pixels outside its "
                                        f"corners, such as {outside[:3]}")

            def chips(image):
                """The device row through the middle of each context chip in the open drawer, top to bottom."""
                x, rows, start = round((960 - WORK_WIDTH + 25) * scale), [], None
                for y in range(window.canvas_height + 1):
                    inside = y < window.canvas_height and match(image.getpixel((x, y)), "header")
                    if inside and start is None:
                        start = y
                    elif not inside and start is not None:
                        if y - start >= 10 * scale:
                            rows.append((start + y) // 2)
                        start = None
                return rows

            # These context targets fit left of the drawer, so the chips select them without moving the camera.
            window.xdo("key", "h")
            image = shows("the drawer shows three context chips", lambda image: len(chips(image)) == 3)
            rows = chips(image) if image else []
            targets = ("obj_edge1", "tile", TILE_SIDES), ("obj_rect", "shape", BARE_SIDES), \
                ("obj_arrow", "arrow", BARE_SIDES)
            for row, (id, label, inside) in zip(rows, targets):
                frame = at(id)
                window.xdo("mousemove", "--window", window.id, round((960 - WORK_WIDTH + 36) * scale), row, "click", 1)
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
                    return hits_card(short, 4, (point[0] / scale, point[1] / scale))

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
                    # The outermost pixel whose own corner is within the tile's bounds.
                    miss = tuple(math.ceil(at * scale) if at == least else math.ceil(at * scale) - 1
                                 for at, least in ((cx, x), (cy, y)))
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
            """The board between the toolbar and Prompt with their shadows, which make room for the panel."""
            return (0, 50 + SHADOW_BELOW, drawer_left(window) - SHADOW_SIDE, window.canvas_height - 100 - SHADOW_ABOVE)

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

        def drawer(row, detail, last=False, same_canvas_as=None, outline=None, other_ask_than=None):
            options = DRAWER_DETAIL[detail]

            def check(image):
                state = drawer_state(window, image)
                require(state is not None, "drawer is closed")
                rows = state["rows"]
                if last:
                    require(state["focused"] == len(rows) - 1 and rows[-1][1] <= window.canvas_height - 12 and
                            len(rows) >= 5, f"highlighted row is not the last row, fully scrolled into view: {state}")
                else:
                    require(row in (None, state["focused"]), f"highlighted row {state['focused']}, expected {row}")
                seen = state["options"]
                require(len(seen) == len(options), f"{detail}: {len(seen)} options drawn, expected {len(options)}")
                for drawn, (recommended, why) in zip(seen, options):
                    require(drawn["recommended"] == recommended, f"{detail}: recommendation drawn wrong: {drawn}")
                    require(drawn["label_ink"] >= 10, f"{detail}: option label not drawn: {drawn}")
                    require((len(drawn["lines"]) > 1) == (drawn["why_ink"] >= 10) == why,
                            f"{detail}: option reason drawn wrong: {drawn}")
                # Browsing shows the note to click into, as its placeholder, and nothing typing there.
                note = state["note"]
                require(note is not None and not note["ring"] and note["ink"] == 0 and note["placeholder"] >= 10,
                        f"{detail}: the note's placeholder is not drawn: {note}")
                # Every chip opens something but the one whose tile has gone.
                expected_chips = [True, False, True, True] if detail in ("obj_ship", "obj_merge") else []
                require(len(state["context"]) == len(expected_chips),
                        f"{detail}: wrong number of context chips: {state['context']}")
                for chip, live in zip(state["context"], expected_chips):
                    require(chip["ink"] >= 10 and (chip["live"] >= 10) == live,
                            f"{detail}: context label not drawn correctly: {chip}")
                if expected_chips:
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
                    width = drawer_left(window)
                    bounds = canvas_outline(image, width, window.canvas_height - 116)
                    require(bounds is not None, "no selected object on the canvas")
                    left, top, right, bottom = bounds
                    center = ((left + right) / 2, (top + bottom) / 2)
                    require(abs(right - left - outline) <= 8 and abs(center[0] - width / 2) <= 4 and
                            abs(center[1] - window.canvas_height / 2) <= 8,
                            f"selected object outline {bounds} is not centered beside the drawer")
                    state["outline"] = bounds
                return dict(detail=detail, **state)
            return check

        def host_cancels(id):
            nonlocal started
            started = time.monotonic()
            # Kept, so that the host does not archive it before the journey ends.
            require(rpc(endpoint, "object.update", id=id, props=dict(status="cancelled", keep=True))["object"]["id"] == id,
                    "host did not cancel the ask")
            current = rpc(endpoint, "board.get", board=board)
            revisions.append(current["revision"])
            until(f"viewer loads revision {current['revision']}", proc, lambda: require(
                f"board.get loaded board={board} revision={current['revision']} " in log.read_text(), "not yet"))
            return current

        def opened(image):
            # The first frames can come before the settings have been read.
            require(match(image.getpixel((window.width // 2, window.canvas_height - 15)), "floating"), "Prompt is not shown")
            return closed(image)

        step("01-closed", opened)

        def zoomed(image):
            require(ImageChops.difference(image.crop(canvas_box()), shots["01-closed"].crop(canvas_box())).getbbox(),
                    "zoom unchanged")
            return closed(image)

        step("02-closed-25", zoomed, "2")
        # Chords are not shortcuts: none of them may open the drawer, select, move the camera or quit.
        step("03-chords-ignored-h-opens", drawer(0, "obj_ship", same_canvas_as="02-closed-25"),
             "ctrl+h", "ctrl+alt+n", "alt+n", "super+q", "alt+Home", "ctrl+1", "alt+Right",
             "shift+h", "shift+q", "shift+Home", "shift+3", "shift+Right", "shift+Down", "h")
        settled("03-chords-ignored-h-opens")

        def click_chip(chip):
            nonlocal started
            started = time.monotonic()
            # The pointer leaves again, before the chip shows its whole text.
            window.xdo("mousemove", "--window", window.id, *chip["click"], "click", 1,
                       "mousemove", "--window", window.id, 100, 300)

        drawable, gone, *_ = receipt["frames"]["03-chords-ignored-h-opens"]["context"]
        click_chip(gone)
        step("03a-inert-context", drawer(0, "obj_ship", same_canvas_as="03-chords-ignored-h-opens"))
        settled("03a-inert-context")
        click_chip(drawable)
        step("03b-context-centers-target", drawer(0, "obj_ship", outline=90))
        require(rpc(endpoint, "board.get", board=board) == snapshot, "context clicks changed the board")

        others = len(DRAWER_CARDS) - 2
        step("04-down-scrolls-to-the-last", drawer(None, "later", last=True), *["Down"] * others)
        step("05-up-is-another-question", drawer(None, "later", other_ask_than="04-down-scrolls-to-the-last"), "Up")
        step("06-up-to-the-top", drawer(0, "obj_ship"), *["Up"] * (others - 1))
        step("07-down", drawer(1, "obj_badge"), "Down")
        step("08-down", drawer(2, "obj_archive"), "Down")
        step("09-up", drawer(1, "obj_badge"), "Up")
        step("10-enter-selects", drawer(1, "obj_badge", outline=115), "Return")
        step("11-n-next", drawer(2, "obj_archive", outline=115), "n")
        step("12-shift-n-previous", drawer(1, "obj_badge", outline=115), "shift+n")
        # Its ring has come in full before the canvas is compared.
        quiet(proc)
        shots["12-shift-n-previous"] = window.capture()
        # Down moves off the selected ask, so a chord that selects, moves, closes or quits shows.
        step("13-down-chords-ignored", drawer(2, "obj_archive", same_canvas_as="12-shift-n-previous"),
             "Down", "alt+n", "alt+Down", "super+j", "ctrl+Return", "alt+h",
             "ctrl+Escape", "super+q", "shift+Down", "shift+j", "shift+Return", "shift+h", "shift+Escape",
             "shift+q", "shift+Home", "shift+3")
        settled("13-down-chords-ignored")
        host_cancels("obj_archive")
        step("14-live-removal-same-row", drawer(2, "obj_merge"))
        last = host_cancels("obj_ship")
        step("15-live-removal-follows-ask", drawer(1, "obj_merge"))

        window.xdo("windowsize", "--sync", window.id, 560, window.height)
        geometry = window.xdo("getwindowgeometry", "--shell", window.id)
        window.width = int(re.search(rb"^WIDTH=(\d+)$", geometry, re.M)[1])
        require(window.width == 560, f"viewer window did not narrow to 560 px: {window.width}")
        step("16-narrow-560", drawer(1, "obj_merge"))
        step("17-h-closes", closed, "h")
        step("18-h-reopens-on-selection", drawer(0, "obj_badge"), "h")
        step("19-escape-closes", lambda image: closed(image, same_canvas_as="17-h-closes"), "Escape")
        window.quit()

        requests = [payload for _, kind, payload in wire.records() if kind == "request"]
        methods = [payload["method"] for payload in requests]
        require(methods == ["events.subscribe"] + ["board.get"] * len(revisions), f"unexpected viewer requests: {methods}")
        require(all(scoped(payload, board) for payload in requests), "viewer named another board")
        require(rpc(endpoint, "board.get", board=board) == last, "viewer changed the board")
        require(not any((box.home / "zmx").glob("*")), "drawer journey created terminal session files")
        receipt["drawer"] = dict(viewer_requests=methods, host_revisions=revisions, board_unchanged_by_viewer=True)


SSH_TARGET = "proof@remote-host"
# The remote shell should only add -N for netcat implementations with shutdown on EOF.
NC_SHUTDOWN = '$(nc -h </dev/null 2>&1 | grep -q "^[[:space:]]*-N[[:space:]].*EOF" && echo -N)'
SSH_ARGS = ["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=10",
            "-o", "ServerAliveCountMax=3", "--", SSH_TARGET, "nc", "-U", NC_SHUTDOWN]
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
# The work panel's commands, which are not the link that this proves.
if args[-1:] and args[-1].startswith("/bin/sh -c "):
    os.execv("/bin/sh", ["sh", "-c", args[-1]])
custom = args[:1] == ["--proof-custom"]
if custom:
    args.pop(0)
    helper = subprocess.Popen(["sleep", "30"], stdin=subprocess.DEVNULL)
else:
    helper = None
calls = Path(config["calls"])
previous = [json.loads(line) for line in calls.read_text().splitlines()] if calls.exists() else []
earlier = [pid for row in previous for pid in (row["pid"], row["helper"]) if pid]
with calls.open("a") as log:
    log.write(json.dumps(dict(pid=os.getpid(), args=args, helper=helper.pid if helper else None,
                              running=[pid for pid in earlier if Path(f"/proc/{pid}").exists()])) + "\n")


def refuse(problem):
    print(f"fake ssh: {problem}", file=sys.stderr, flush=True)
    sys.exit(255)


if args[:-1] != config["prefix"] or args[-1] not in config["sockets"]:
    refuse(f"unexpected arguments {args!r}")
# sshd joins the words after the target with spaces for the shell to split again.
command = " ".join(args[len(config["prefix"]) - 3:])
for usage, flags in [("  -N  Shutdown the network socket after EOF on stdin", [b"-N"]),
                     ("  -N num_probes  TCP adaptive write timeout", [])]:
    script = r'nc() { echo "$usage" >&2; }; printf "%s\0" ' + command
    words = subprocess.run(["/bin/sh", "-c", script], env=dict(HOME=config["home"], PATH=os.defpath, usage=usage),
                           capture_output=True, check=True).stdout.split(b"\0")[:-1]
    if words != [b"nc", b"-U", *flags, os.fsencode(config["sockets"][args[-1]])]:
        refuse(f"the host's shell read {words!r} for {usage!r}")
path = config["sockets"][args[-1]]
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
        require(all(scoped(row["request"], board if index < 7 else MISSING_BOARD) for index, row in enumerate(requests)),
                "viewer named another board")
        require(rpc(endpoint, "board.get", board=board) == latest, "viewer changed the board")
        receipt["ssh"] = dict(target=SSH_TARGET, relays=[call["args"] for call in every], requests=methods,
                              host_revisions=[snapshot["revision"], edited["revision"], latest["revision"]],
                              board_unchanged_by_viewer=True, relays_reaped_before_the_next_started=True,
                              relays_reaped_before_their_viewer_exited=True)


def prove_connect(box, viewer, easld, receipt, save):
    remote = box.scratch / "remote"
    default = remote / ".local" / "state" / "easl" / "easl.sock"
    quoted = remote / "easl state" / "it's.sock"
    for endpoint in (default, quoted):
        endpoint.parent.mkdir(mode=0o700, parents=True)
    bin_dir = box.scratch / "bin"
    bin_dir.mkdir(mode=0o700)
    calls, traffic = box.scratch / "ssh-calls.jsonl", box.scratch / "ssh-traffic.jsonl"
    save_json(bin_dir / "ssh.json", dict(calls=str(calls), traffic=str(traffic), home=str(remote), prefix=SSH_ARGS,
                                         sockets={SSH_SOCKET_WORDS[None]: str(default),
                                                  SSH_SOCKET_WORDS[SSH_QUOTED_SOCKET]: str(quoted)}))
    fake_ssh = bin_dir / "ssh"
    fake_ssh.write_text(f"#!{sys.executable}{FAKE_SSH}", encoding="utf-8")
    fake_ssh.chmod(0o700)
    config = box.scratch / "desktop-config"
    config_dir(config)

    def rows(path):
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def relays(proc, *sockets, watched=()):
        """The PIDs of the links to a host, one after another, and of the background tabs' own relays. Such a relay
        asks for the events of its one board, and may start while the link before it still runs."""
        def probe():
            found, asked = rows(calls), {}
            for row in rows(traffic):
                asked.setdefault(row["pid"], row["request"]["params"])
            require(all(call["pid"] in asked for call in found), f"an ssh call has asked for nothing yet: {found}")
            links, watchers = ([call for call in found if ("board" in asked[call["pid"]]) == watches]
                               for watches in (False, True))
            for kind, expected in ((links, sockets), (watchers, watched)):
                require([call["args"] for call in kind] == [SSH_ARGS + [SSH_SOCKET_WORDS[socket]] for socket in expected],
                        f"unexpected ssh calls: {kind}, not to {expected}")
            pids = [call["pid"] for call in links]
            require(not any(set(call["running"]) & set(pids) for call in links),
                    f"a relay started before its predecessor was reaped: {links}")
            return pids, [call["pid"] for call in watchers]

        return until("ssh calls", proc, probe)

    def reaped(pids):
        require(all(not Path(f"/proc/{pid}").exists() for pid in pids), f"ssh relays outlived the viewer: {pids}")

    def host(stack, name, endpoint, size):
        directory = box.scratch / name
        directory.mkdir(mode=0o700)
        private = stack.enter_context(Sandbox(directory, box.out))
        root = directory / "board"
        root.mkdir()
        note = card(f"obj_{name}_host", "note", (0, 0, *size), 1, 1, title=f"{name.capitalize()} host",
                    markdown=f"Private board {name}")
        board = seed(private.home, root, [note])
        private.identities.update({board: f"<{name}>", str(box.scratch): "<scratch>"})
        box.identities[board] = f"<{name}>"
        stack.enter_context(private.daemon(f"easld-{name}", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, f"{name} fixture did not open")
        return board, note

    def launcher(window, name, started, previous_title=None, *, needs_recents=False):
        middle = window.width // 2
        left = middle - 240
        title = (left + 13, 68, middle, 97)

        def check(image):
            border = image.getpixel((middle, 56))
            require(match(border, "edge") and match(image.getpixel((middle, 65)), "floating"),
                    "the host launcher panel has not appeared")
            ink = bright_pixels(image, title)
            require(ink >= 20, "the host launcher has no heading")
            if previous_title is not None:
                require(not identical(previous_title, image.crop(title)), "the switch dialog still has the launcher's heading")
            if needs_recents:
                require(all(bright_pixels(image, (left + 22, y, middle, y + 18)) >= 20
                            for y in (235, 281)), "both recent host rows have not appeared")
            return dict(heading_ink_pixels=ink)

        return frame(window, receipt, name, check, started).crop(title)

    def live(window, name, fixture, started):
        board, note = fixture
        layout = PerfBoard([note])
        camera = layout.opens(window)
        _, x, y = camera
        left, top = math.floor(x), math.floor(y)

        def probe():
            image = layout.check(window, camera)
            ink = bright_pixels(image, (left + 8, top + 4, left + 160, top + 25))
            require(ink >= 20, f"no title ink for {note['id']}")
            return image, dict(board=box.normalize(board), object=note["id"], title_ink_pixels=ink,
                               **footer(window, image))

        image, observations = until(name, window.process, probe)
        image.save(box.out / f"{name}.png")
        receipt["frames"][name] = dict(first_verified_capture_ms=elapsed(started), **observations)

    def ssh(window, socket=None):
        window.xdo("key", "--delay", 25, "Tab", "Return")
        window.xdo("type", "--delay", 20, SSH_TARGET)
        if socket is not None:
            window.xdo("key", "Tab")
            window.xdo("type", "--delay", 20, socket)
        window.xdo("key", "Return")

    def saved_recents(proc, path, expected):
        def probe():
            require(path.exists(), "recent.json has not appeared")
            text = path.read_text()
            require(json.loads(text) == expected, f"unexpected saved recents: {text}")
            return json.loads(box.normalize(text))

        return until("saved recents", proc, probe)

    def lock_contention(proc):
        pid = str(proc.pid)
        tasks = Path(f"/proc/{pid}/task")
        lock_wait = "locks_lock_inode_wait"

        def probe():
            main = (tasks / pid / "wchan").read_text().strip()
            if main == lock_wait:
                return main
            for thread in tasks.iterdir():
                if thread.name == pid:
                    continue
                try:
                    if (thread / "wchan").read_text().strip() == lock_wait:
                        return main
                except (FileNotFoundError, ProcessLookupError):
                    continue
            raise AssertionError("no viewer thread is waiting on recent.lock")

        main = until("recent.lock contention", proc, probe)
        require(main != lock_wait, "the viewer's main thread is blocked on recent.lock")
        return dict(main_wchan=main, worker_wchan=lock_wait)

    with ExitStack() as stack:
        first = host(stack, "first", default, (320, 166))
        second = host(stack, "second", quoted, (488, 268))
        display, viewer_env = software_display(box, stack)
        env = dict(viewer_env, PATH=f"{bin_dir}:{os.defpath}", EASL_DESKTOP_CONFIG_DIR=str(config),
                   EASL_DAEMON_BIN=str(box.scratch / "absent-easld"))

        started = time.monotonic()
        with box.child("connect-viewer", viewer, env=env) as (proc, _):
            window = Window(box, display, proc)
            title = launcher(window, "connect-01-launcher", started)
            relays(proc)
            started = time.monotonic()
            ssh(window)
            live(window, "connect-02-first-board", first, started)
            (first_pid,), _ = relays(proc, None)

            started = time.monotonic()
            window.xdo("key", "ctrl+alt+super+o")
            launcher(window, "connect-03-switch-host", started, title)
            require(relays(proc, None) == ([first_pid], []) and Path(f"/proc/{first_pid}").exists(),
                    "opening Switch Host replaced or stopped the current relay")
            started = time.monotonic()
            ssh(window, SSH_QUOTED_SOCKET)
            live(window, "connect-04-second-board", second, started)
            # The first board's tab stays, in the background.
            pids, watchers = relays(proc, None, SSH_QUOTED_SOCKET, watched=(None,))
            reaped([first_pid])
            recents = saved_recents(proc, config / "recent.json", [
                dict(kind="ssh", target=SSH_TARGET, socket=SSH_QUOTED_SOCKET, board=second[0]),
                dict(kind="ssh", target=SSH_TARGET, board=first[0]),
            ])
            window.quit()
            reaped(pids + watchers)

        details = receipt["connect"] = dict(recents=recents)
        save()

        settings, fields = config / "settings.json", (config / "settings.json").read_bytes()
        settings.unlink()
        os.mkfifo(settings)

        def write_late():
            """The settings come well after the board does. Its first view still has to fit above their footer."""
            with settings.open("wb") as pipe:
                until("the board's relay", proc, lambda: require(any(
                    row["pid"] == call["pid"] and row["request"]["method"] == "board.get"
                    for call in rows(calls)[known:] for row in rows(traffic)), "the board was not asked for"))
                time.sleep(0.5)
                pipe.write(fields)

        known, started = len(rows(calls)), time.monotonic()
        with box.child("connect-restart", viewer, env=env) as (proc, _):
            late = threading.Thread(target=write_late, daemon=True)
            late.start()
            window = Window(box, display, proc)
            # A bare launch goes back to the host that was left.
            live(window, "connect-05-reopened-second-board", second, started)
            late.join()
            settings.unlink()
            settings.write_bytes(fields)
            started = time.monotonic()
            window.xdo("key", "ctrl+alt+super+o")
            launcher(window, "connect-05-recents", started, needs_recents=True)
            relays(proc, None, SSH_QUOTED_SOCKET, SSH_QUOTED_SOCKET, watched=(None, None))
            started = time.monotonic()
            # Down starts on the newest (second host), then Up wraps to the first host.
            window.xdo("key", "--delay", 25, "Down", "Up", "Return")
            live(window, "connect-06-reconnected-first-board", first, started)
            pids, watchers = relays(proc, None, SSH_QUOTED_SOCKET, SSH_QUOTED_SOCKET, None,
                                    watched=(None, None, SSH_QUOTED_SOCKET))
            window.quit()
            reaped(pids + watchers)

        requests = rows(traffic)
        for pid, (board, _) in zip(pids, (first, second, second, first)):
            reads = {row["request"]["params"]["board"] for row in requests
                     if row["pid"] == pid and row["request"]["method"] == "board.get"}
            require(reads == {board}, f"relay {pid} read {reads}, not {board}")
        details.update(relays_reaped_before_replacement=True, relays_reaped_before_viewer_exit=True,
                       reconnected_board=box.normalize(first[0]))

        no_recents, auto = box.scratch / "no-recents", box.scratch / "auto-local"
        for directory in (no_recents, auto):
            config_dir(directory)
        local_env = dict(env, EASL_SOCKET=str(default), EASL_DESKTOP_CONFIG_DIR=str(no_recents))
        started = time.monotonic()
        auto_env = dict(local_env, EASL_SOCKET=str(box.scratch / "absent.sock"),
                        XDG_STATE_HOME=str(default.parents[1]), EASL_DESKTOP_CONFIG_DIR=str(auto))
        with box.child("connect-auto-local", viewer, env=auto_env) as (proc, _):
            window = Window(box, display, proc)
            live(window, "connect-07-auto-local", first, started)
            window.quit()
        started = time.monotonic()
        with box.child("connect-force-local", viewer, "--connect", "--no-recent", "--board", first[0],
                       env=local_env) as (proc, _):
            window = Window(box, display, proc)
            launcher(window, "connect-08-forced-with-local-ready", started)
            started = time.monotonic()
            window.xdo("key", "--delay", 25, "Return", "Return")
            live(window, "connect-09-chosen-local", first, started)
            window.quit()
        # `client-id` names this installation, not a host.
        written = {path.name for path in no_recents.iterdir()} - {"settings.json", "client-id"}
        require(not written, f"--no-recent wrote host metadata: {written}")
        details.update(auto_connected_to_private_socket=True, forced_launcher_with_socket=True, no_recent_writes=True)

        command = " ".join(f"'{arg}'" for arg in (str(fake_ssh), "--proof-custom", *SSH_ARGS, SSH_SOCKET_WORDS[None]))
        started = time.monotonic()
        with box.child("connect-custom", viewer, "--relay", command, "--no-recent", env=env) as (proc, _):
            window = Window(box, display, proc)
            live(window, "connect-10-custom-board", first, started)
            custom = rows(calls)[-1]
            old = [custom["pid"], custom["helper"]]
            require(all(pid and Path(f"/proc/{pid}").exists() for pid in old),
                    f"custom relay did not start and keep its helper: {custom}")
            # Keep a handle to the fixture helper so a proof failure cannot leave it running.
            helper = os.pidfd_open(custom["helper"])
            try:
                started = time.monotonic()
                window.xdo("key", "ctrl+alt+super+o")
                launcher(window, "connect-11-switch-custom", started)
                started = time.monotonic()
                ssh(window, SSH_QUOTED_SOCKET)
                live(window, "connect-12-replaced-custom-board", second, started)
                pids, watchers = relays(proc, None, SSH_QUOTED_SOCKET, SSH_QUOTED_SOCKET, None, None, SSH_QUOTED_SOCKET,
                                        watched=(None, None, SSH_QUOTED_SOCKET, None))
                require(pids[-2] == old[0], "custom relay fixture did not run as expected")
                reaped(old)
                window.quit()
                reaped(pids + watchers)
            finally:
                try:
                    signal.pidfd_send_signal(helper, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                finally:
                    os.close(helper)
        details.update(custom_relay_and_helper_reaped_before_replacement=True)

        locked_config = box.scratch / "locked-recents"
        config_dir(locked_config)
        recent = locked_config / "recent.json"
        locked_env = dict(local_env, EASL_DESKTOP_CONFIG_DIR=str(locked_config))
        lock_proof = details["recent_lock"] = {}
        with (locked_config / "recent.lock").open("x+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            started = time.monotonic()
            with box.child("connect-quit-while-locked", viewer, env=locked_env) as (proc, _):
                window = Window(box, display, proc)
                lock_proof["quitting_viewer"] = lock_contention(proc)
                live(window, "connect-13-board-while-locked", first, started)
                started = time.monotonic()
                window.xdo("key", "ctrl+alt+super+o")
                launcher(window, "connect-14-sheet-while-locked", started)
                started = time.monotonic()
                window.xdo("key", "Escape")
                live(window, "connect-15-sheet-closed-while-locked", first, started)
                window.quit()
            require(not recent.exists(), "the viewer wrote recent.json while the lock was held")
            lock_proof["quit_while_locked"] = True

            # The exited viewer cannot finish its queued save. Release the lock with a second viewer still alive.
            started = time.monotonic()
            with box.child("connect-save-after-unlock", viewer, env=locked_env) as (proc, _):
                window = Window(box, display, proc)
                lock_proof["saving_viewer"] = lock_contention(proc)
                live(window, "connect-16-saving-viewer-while-locked", first, started)
                require(not recent.exists(), "the surviving viewer wrote recent.json before unlock")
                lock_proof["file_absent_before_unlock"] = True
                fcntl.flock(lock, fcntl.LOCK_UN)
                lock_proof["saved_after_unlock"] = saved_recents(
                    proc, recent, [dict(kind="local", socket=str(default), board=first[0],
                                        roots=[str(box.scratch / "first" / "board")])])
                window.quit()


ANSWER_CARDS = [
    card("obj_builder", "terminal", (0, 0, 360, 240), 1, 1, title="Builder",
         agent={"kind": "fixture", "model": "fixture/model"}),
    ask("obj_ship", (0, 300, 460, 244), "Ship the answer path?",
        [("now", "Ship now", "The fix is small and green"), ("later", "After the freeze", None), ("never", "Never", None)],
        "now", asker={"tile": "obj_builder"}),
    ask("obj_badge", (0, 700, 460, 244), "Pick the badge color?",
        [("accent", "Accent blue", None), ("muted", "Muted grey", None)], "muted", asker={"name": "cos", "host": "mini"}),
    ask("obj_note", (0, 1100, 460, 194), "What should the release be called?", [], asker={"name": "Janitor"}),
    ask("obj_both", (0, 1500, 460, 244), "Merge #31 before the freeze?",
        [("yes", "Yes", None), ("no", "No", None)], asker={"name": "Reviewer"}),
    ask("obj_cancelled", (0, 1900, 460, 244), "Archive the old tiles?",
        [("archive", "Archive", None), ("keep", "Keep them", None)], asker={"name": "Janitor"}),
    ask("obj_changed", (0, 2300, 460, 244), "Rename the lane?",
        [("rename", "Rename it", None), ("same", "Keep the name", None)], asker={"name": "Queue"}),
    ask("obj_last", (0, 2700, 460, 194), "Anything else?", [("no", "No", None)], asker={"name": "Queue"}),
]
ASKS = len(ANSWER_CARDS) - 1
# Typed into a note. Every letter is a key that a shortcut would take (h the drawer, q quit, n the next ask, r retry, a
# answer, j and k rows) and so are the digits, so only a note that keeps all its keys comes out whole.
NOTE_TEXT = "quiet hat near ask: 1 2 jk r"
READS = ["events.subscribe", "board.get"]


def reddish(image, box):
    """How many pixels in `box` are the red of an error line, which nothing else in the drawer uses. Its green and blue
    stay level however its edges blend, where the edges of the amber notice keep their green well above their blue."""
    return sum(r > 0xc0 and g < 0x90 and b < 0x90 and abs(g - b) < 0x20 for r, g, b in image.crop(box).getdata())


def amber(image, box):
    """How many pixels in `box` are the amber of the notice that an ask's question changed under its answer."""
    return sum(match(rgb, "stale") for rgb in image.crop(box).getdata())


class Answering:
    """Drives the drawer's answer controls in a viewer window, and reads what the host and the wire recorded."""

    def __init__(self, receipt, name, window, proc, endpoint, board, requests):
        self.receipt, self.name, self.window, self.proc = receipt, name, window, proc
        self.endpoint, self.board, self.requests = endpoint, board, requests
        self.started = time.monotonic()
        # Where the highlighted ask's options, note and controls start, relative to its row's top.
        self.offsets, self.note, self.bottom = [], None, 34

    # -- the host and the wire
    def host(self, id):
        """`id` as the board the viewer follows holds it, whatever other open board holds an object of that ID."""
        return object_on(self.endpoint, self.board, id)

    def updates(self):
        return [request for request in self.requests() if request["method"] == "object.update"]

    def await_updates(self, count):
        def probe():
            require(len(self.updates()) == count, f"{len(self.updates())} object.update requests, expected {count}")
            return self.updates()
        return until(f"{count} object.update requests", self.proc, probe)

    def settled(self, count):
        """After a pause no other answer has been sent: nothing sends twice."""
        time.sleep(0.4)
        require(len(self.updates()) == count, f"{len(self.updates())} object.update requests, expected {count}")

    def only_reads(self):
        kinds = [request["method"] for request in self.requests()]
        require(set(kinds) == set(READS), f"the viewer wrote before any answer was confirmed: {kinds}")

    def exact(self, update, id, rev, **answer):
        """The request is exactly API v2's `object.update` that answers a question, on the board the viewer follows and
        in the opening of it that the host reports now: no caller, no step."""
        opening = rpc(self.endpoint, "board.get", board=self.board)["opening"]
        require(update == dict(id="easl-viewer-answer", method="object.update",
                               params=dict(id=id, board=self.board, opening=opening, rev=rev,
                                           props=dict(status="answered", answer=answer))),
                f"unexpected answer request: {update}")

    def answered(self, id, **answer):
        """The host recorded exactly `answer`, stamped as the user's."""
        def probe():
            props = self.host(id)["props"]
            require(props["status"] == "answered", f"{id} is {props['status']}")
            return props
        stored = dict(until(f"{id} answered", self.proc, probe)["answer"])
        require(stored.pop("by") == {"kind": "user"}, f"{id}: answer.by is not the user: {stored}")
        require(re.fullmatch(r"\d{4}-\d\d-\d\dT[\d:.]+Z", stored.pop("at")), f"{id}: answer.at is not a timestamp")
        require(stored == answer, f"{id}: host recorded {stored}, expected {answer}")

    def unanswered(self, id, status):
        props = self.host(id)["props"]
        require(props["status"] == status and "answer" not in props, f"{id} was changed by an answer: {props}")

    # -- the screen
    def keys(self, *keys):
        self.started = time.monotonic()
        self.window.xdo("key", "--delay", 20, *keys)

    def type(self, text):
        self.started = time.monotonic()
        self.window.xdo("type", "--delay", 25, text)

    def hold(self, key, seconds):
        """Hold `key` down for `seconds`, as long as X11 takes to repeat it, then let it up."""
        self.started = time.monotonic()
        self.window.xdo("keydown", key, "sleep", seconds, "keyup", key)

    def click(self, x, y, repeat=1, delay=15):
        """Click at (x, y), `repeat` times, `delay` ms apart: a double click if they are within 400 ms of each other."""
        self.started = time.monotonic()
        self.window.xdo("mousemove", "--window", self.window.id, x, y, "click", "--repeat", repeat, "--delay", delay, 1)

    def left(self):
        return drawer_left(self.window)

    def look(self, name, rows, focused=0, picked=None, error=False, note=False, stale=False, typing=None,
             written=None, review=False):
        """Capture until the drawer shows `rows` asks with row `focused` highlighted, option `picked` ringed (none for
        -1; None captures the ask as it is, with its controls' places), an error line or none, the notice that the
        question changed or none, keys typing into the note or not and text written in it or not (None for either),
        and a footer."""
        def check(image):
            try:
                return examine(image)
            except AssertionError:
                image.save(self.window.sandbox.out / f"{self.name}-{name}-failed.png")
                raise

        def examine(image):
            state = drawer_state(self.window, image)
            require(state is not None, "drawer is closed")
            require(len(state["rows"]) == rows and state["focused"] == focused,
                    f"{len(state['rows'])} rows with row {state['focused']} highlighted, expected {rows} and {focused}")
            left, (top, _), field = self.left(), state["rows"][state["focused"]], state["note"]
            if picked is None:
                self.offsets = [(option["top"] + option["bottom"]) // 2 - top for option in state["options"]]
                self.note = (field["top"] + field["bottom"]) // 2 - top if field else None
                self.bottom = max([box["bottom"] - top for box in [*state["options"], field] if box], default=34)
            elif not note:
                for index, offset in enumerate(self.offsets):
                    ringed = match(image.getpixel((left + 18, top + offset)), "ink")
                    require(ringed == (index == picked), f"option {index} ring is {ringed}, picked is {picked}")
            if typing is not None:
                require(field is not None and field["ring"] == typing, f"note typing expected {typing}: {field}")
            if written is not None:
                require(field is not None and (field["ink"] >= 10) == written, f"note text expected {written}: {field}")
            area = (left, 0, self.window.width, self.window.canvas_height)
            require((reddish(image, area) >= 10) == error, f"error line expected {error}: {reddish(image, area)}")
            require((amber(image, area) >= 10) == review, f"question-updated notice expected {review}: "
                                                           f"{amber(image, area)}")
            return dict(rows=rows, focused=focused, picked=picked, error=error, review=review,
                        **footer(self.window, image, stale))
        return frame(self.window, self.receipt, f"{self.name}-{name}", check, self.started)

    def click_row(self, index):
        """Click row `index` on its question, away from any of its controls."""
        state = drawer_state(self.window, self.window.capture())
        self.click(self.left() + 60, state["rows"][index][0] + 12)

    def click_note(self):
        """Click the highlighted ask's note, where the last look that took its places found it."""
        require(self.note is not None, "the highlighted ask shows no note to click")
        self.click(self.left() + 60, self.row_top() + self.note)

    def row_top(self):
        state = drawer_state(self.window, self.window.capture())
        return state["rows"][state["focused"]][0]

    def option(self, index):
        self.click(self.left() + 60, self.row_top() + self.offsets[index])

    def buttons(self, image, below=None):
        """The highlighted question's buttons in `image`: the top and bottom of their row, and the span of each, Answer
        or Keep answer, then Dismiss, which is left of it. They are the first solid run below `below`, which defaults to
        the bottom of the options and note where the last look found them."""
        state = drawer_state(self.window, image)
        left, (top, end) = self.left(), state["rows"][state["focused"]]
        from_y = top + self.bottom + 2 if below is None else below

        def solid(rgb):
            return match(rgb, "header") or match(rgb, "ink")

        # Along the padding of the buttons, beside and above their labels, which would cut the runs.
        found = runs([image.getpixel((self.window.width - 24, y)) for y in range(from_y, end)], solid, 16)
        require(found, "no answer buttons below the options")
        run, y = (from_y + at for at in found[0])
        spans = [(left + 19 + start, left + 19 + stop) for start, stop in runs(
            [image.getpixel((x, run + 6)) for x in range(left + 19, self.window.width - 16)], solid, 40)]
        require(len(spans) == 2, f"expected Dismiss and Answer buttons, found {spans}")
        return run, y, spans[::-1]

    def press(self, which, repeat=1):
        """Click a button of the highlighted question: 0 is Answer, 1 is Dismiss."""
        top, bottom, spans = self.buttons(self.window.capture())
        self.click((spans[which][0] + spans[which][1]) // 2, (top + bottom) // 2, repeat)


ANSWER_SCREEN = (1280, 1400)
ANSWER_HEIGHT = 1200


def lengthen(window, height=ANSWER_HEIGHT):
    """Make the window `height` tall, by default tall enough for every ask's row beside the open ask's answer, so that
    the drawer's row count is the number of open asks."""
    window.xdo("windowsize", "--sync", window.id, window.width, height)
    window.height = height
    window.canvas_height = height - 44
    geometry = window.xdo("getwindowgeometry", "--shell", window.id)
    require(int(re.search(rb"^HEIGHT=(\d+)$", geometry, re.M)[1]) == height, "viewer window did not take its height")


def answer_basics(run, rows):
    """Answer three asks by mouse, by keyboard and by typing, requiring each as the host recorded it. `rows` open asks
    in the drawer, the first obj_ship; returns how many remain."""
    run.keys("h")
    run.look("01-drawer", rows)
    run.only_reads()

    # Browsing never writes: moving, selecting, and chords that are not the answer keys.
    run.keys("Down", "Up", "Return", "n", "shift+n", "ctrl+a", "alt+a", "ctrl+Return", "shift+Return")
    run.look("02-browsed", rows)
    run.only_reads()

    # `a` only composes: it picks the recommended option, sends nothing, and Esc drops it without closing the drawer.
    run.keys("a")
    run.look("03-a-picks-the-recommended", rows, picked=0)
    run.only_reads()
    run.keys("Escape")
    run.look("04-escape-drops-the-draft", rows)
    run.only_reads()

    # A click picks, another unpicks, and only Answer sends: here clicked twice at once.
    run.option(1)
    run.look("05-click-picks", rows, picked=1)
    run.option(1)
    run.look("06-click-unpicks", rows, picked=-1)
    run.option(1)
    run.look("07-click-picks-again", rows, picked=1)
    run.only_reads()
    run.press(0, repeat=2)
    (sent,) = run.await_updates(1)
    run.exact(sent, "obj_ship", 1, option="later")
    run.answered("obj_ship", option="later")
    rows -= 1
    run.look("08-answered-leaves-the-drawer", rows)
    run.settled(1)

    # By keyboard: `a` picks the recommended option, Up moves the pick and not the row, 2 picks, Enter sends. A second
    # Enter at once sends nothing more.
    run.keys("a")
    run.look("09-a-picks-the-recommended", rows, picked=1)
    run.keys("Up")
    run.look("10-up-moves-the-pick", rows, picked=0)
    run.keys("2")
    run.look("11-a-digit-picks", rows, picked=1)
    run.keys("Return", "Return")
    run.answered("obj_badge", option="muted")
    rows -= 1
    run.look("12-enter-answers", rows)
    run.settled(2)
    run.exact(run.updates()[1], "obj_badge", 1, option="muted")

    # An ask without options takes a note. All its keys are the note's while it types, shortcuts included, and a
    # Control chord is not text.
    before = run.window.capture()
    run.keys("a")
    run.look("13-a-asks-for-a-note", rows, picked=-1, note=True)
    run.type(NOTE_TEXT)
    run.keys("ctrl+q", "ctrl+h", "super+q", "shift+Return")
    run.type("line two")
    typed = run.look("14-note-typed", rows, picked=-1, note=True)
    require(ImageChops.difference(before, typed).getbbox(), "the typed note did not change the drawer")
    require(run.proc.poll() is None, "a chord typed into the note quit the viewer")
    run.settled(2)
    run.keys("Return")
    run.answered("obj_note", note=NOTE_TEXT + "\nline two")
    rows -= 1
    run.look("15-the-note-answers", rows)
    run.settled(3)
    run.exact(run.updates()[2], "obj_note", 1, note=NOTE_TEXT + "\nline two")
    return rows


def prove_answers(box, viewer, easld, receipt, save, cases=None):
    """Answer open asks from the drawer, over the host's socket and through `--ssh`, against a private easld: browsing
    writes nothing, only a confirmed click or Enter sends the one `object.update`, the host records it, and the drawer
    follows. Then the failures, over the socket: an ask the host closed first, an ask it changed, a retry after each,
    and a dead link. Then each of ANSWER_CASES, in a fresh host and viewer of its own; `cases` runs only those."""
    receipt["answers"] = {"cases": {}}
    if not cases:
        prove_answers_socket(box, viewer, easld, receipt)
        save()
        prove_answers_ssh(box, viewer, easld, receipt)
        save()
    for name in cases or ANSWER_CASES:
        with ExitStack() as stack:
            session = AnswerSession(box, viewer, easld, receipt, stack, name)
            detail = ANSWER_CASES[name](session) or {}
            if session.proc.poll() is None:
                # A note keeps the keys until the host's reply to its answer is read.
                quiet(session.proc)
                session.window.quit()
            receipt["answers"]["cases"][name] = dict(
                requests=[request["method"] for request in session.requests()], updates=session.run.updates(), **detail)
        save()


def reread_after(records, update):
    """Whether the viewer asked for board.get after its `update`th object.update, before any event reached it."""
    seen = 0
    for _, kind, payload in records:
        if kind == "request" and payload["method"] == "object.update":
            seen += 1
        elif seen == update and kind == "event":
            return False
        elif seen == update and kind == "request" and payload["method"] == "board.get":
            return True
    return False


def open_answer_board(box, name, easld, stack, root, endpoint):
    root.mkdir()
    board = seed(box.home, root, ANSWER_CARDS)
    box.identities[board] = f"<{name}-board>"
    stack.enter_context(box.daemon(f"easld-{name}", easld, endpoint))
    require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
    require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the answer fixture")
    return board


def prove_answers_socket(box, viewer, easld, receipt):
    with ExitStack() as stack:
        endpoint = box.scratch / "socket-host.sock"
        board = open_answer_board(box, "socket", easld, stack, box.scratch / "socket-board", endpoint)
        proxy = box.scratch / "viewer.sock"
        display, viewer_env = software_display(box, stack, ANSWER_SCREEN)
        wire = LiveWire(proxy, endpoint).start(box, stack)
        proc, log = stack.enter_context(box.child("socket-viewer", viewer, "--socket", proxy, "--board", board,
                                                  env=viewer_env))
        window = Window(box, display, proc)
        lengthen(window)

        def sent():
            return [payload for _, kind, payload in wire.records() if kind == "request"]

        run = Answering(receipt, "socket", window, proc, endpoint, board, sent)
        rows = answer_basics(run, ASKS)

        # An option with a note: Down picks the first option, Tab types the note, Enter sends both.
        require(rows == 4, f"{rows} asks remain")
        run.look("16-both", rows)
        run.keys("a")
        run.look("17-a-picks-nothing-to-recommend", rows, picked=-1)
        run.keys("Down")
        run.look("18-down-picks", rows, picked=0)
        run.keys("Tab")
        run.type("with a caveat")
        run.keys("Return")
        run.answered("obj_both", option="yes", note="with a caveat")
        run.settled(4)
        run.exact(run.updates()[3], "obj_both", 1, option="yes", note="with a caveat")
        rows -= 1
        run.look("19-both-answers", rows)

        # An ask the host cancelled first. The viewer is kept from the host's events, so it still shows it open.
        wire.mute_events(True)
        rpc(endpoint, "object.update", id="obj_cancelled", props=dict(status="cancelled"))
        run.look("20-stale-view-still-shows-the-ask", rows)
        run.keys("a", "Down")
        run.look("21-picked-on-a-stale-view", rows, picked=0)
        run.keys("Return")
        run.exact(run.await_updates(5)[4], "obj_cancelled", 1, option="archive")
        run.unanswered("obj_cancelled", "cancelled")
        # The refusal reads the board again, with no event to prompt it, and the ask leaves with its answer.
        rows -= 1
        run.look("22-already-cancelled-leaves", rows)
        require(reread_after(wire.records(), 5), "the viewer did not read the board after the host refused it")

        # An ask the host changed after the viewer last read it: a conflict, which reads the board again too, and so
        # shows the question's new revision. The answer then waits for the user to review it.
        rpc(endpoint, "object.update", id="obj_changed", props=dict(question="Rename the lane now?"))
        revision = run.host("obj_changed")["rev"]
        require(revision == 2, f"obj_changed is at revision {revision}")
        run.keys("a", "Down", "Return")
        run.exact(run.await_updates(6)[5], "obj_changed", 1, option="rename")
        run.look("23-conflict-asks-for-review", rows, picked=0, review=True)
        require(reread_after(wire.records(), 6), "the viewer did not read the board after the conflict")
        run.unanswered("obj_changed", "open")
        wire.mute_events(False)
        # Enter keeps the answer for the question as it is now, and sends nothing.
        run.keys("Return")
        run.look("24-reviewed", rows, picked=0)
        run.settled(6)

        # A dead link: the answer is not sent, and says so. R reconnects, and the draft is still there, composed on the
        # board as the last connection read it: Enter keeps it for the board as this one reads it, then retries.
        wire.disconnect(away=True)
        until("viewer notices the closed link", proc, lambda: require(
            "board stream failed" in log.read_text(), "not yet"))
        run.look("25-disconnected", rows, picked=0, stale=True)
        run.keys("Return")
        run.look("26-nothing-sent-while-disconnected", rows, picked=0, error=True, stale=True)
        run.settled(6)
        wire.back()
        run.keys("r")
        run.look("27-reconnected-keeps-the-draft", rows, picked=0, review=True)
        run.keys("Return")
        run.look("27b-kept-for-the-board-read-again", rows, picked=0)
        run.settled(6)
        run.keys("Return")
        run.answered("obj_changed", option="rename")
        run.exact(run.await_updates(7)[6], "obj_changed", 2, option="rename")
        rows -= 1
        run.look("28-retry-answers", rows)
        window.quit()

        records = wire.records()
        every = sent()
        methods = [payload["method"] for payload in every]
        require(set(methods) == {"events.subscribe", "board.get", "object.update"}, f"unexpected requests {methods}")
        require(methods.count("object.update") == 7 and methods.count("events.subscribe") == 2,
                f"unexpected request counts: {methods}")
        require(all(payload["params"].get("board", board) == board for payload in every), "viewer named another board")
        for update in run.updates():
            require(set(update["params"]) == {"id", "board", "opening", "rev", "props"},
                    f"the answer carries more or less than it needs: {update}")
        require(len([1 for _, kind, _ in records if kind == "connect"]) == 2, "unexpected connection count")
        for id in ("obj_ship", "obj_badge", "obj_note", "obj_both", "obj_changed"):
            require(run.host(id)["props"]["status"] == "answered", f"{id} is not answered")
        require(run.host("obj_last")["props"]["status"] == "open", "the viewer answered an ask it was never told to")
        receipt["answers"]["socket"] = dict(requests=methods, updates=run.updates(),
                                            refused=["obj_cancelled", "obj_changed"], connections=2)


def prove_answers_ssh(box, viewer, easld, receipt):
    """The same answers through `--ssh`: they travel on the one relay that follows the board."""
    remote = box.scratch / "answers-remote"
    endpoint = remote / ".local" / "state" / "easl" / "easl.sock"
    endpoint.parent.mkdir(mode=0o700, parents=True)
    bin_dir = box.scratch / "answers-bin"
    bin_dir.mkdir(mode=0o700)
    calls, traffic = box.scratch / "answers-ssh-calls.jsonl", box.scratch / "answers-ssh-traffic.jsonl"
    save_json(bin_dir / "ssh.json", dict(calls=str(calls), traffic=str(traffic), home=str(remote), prefix=SSH_ARGS,
                                         sockets={SSH_SOCKET_WORDS[None]: str(endpoint)}))
    fake_ssh = bin_dir / "ssh"
    fake_ssh.write_text(f"#!{sys.executable}{FAKE_SSH}", encoding="utf-8")
    fake_ssh.chmod(0o700)

    def requests():
        return [json.loads(line)["request"] for line in traffic.read_text().splitlines()] if traffic.exists() else []

    with ExitStack() as stack:
        board = open_answer_board(box, "ssh", easld, stack, box.scratch / "ssh-board", endpoint)
        display, viewer_env = software_display(box, stack, ANSWER_SCREEN)
        env = dict(viewer_env, PATH=f"{bin_dir}:{os.defpath}")
        with box.child("ssh-answer-viewer", viewer, "--ssh", SSH_TARGET, "--board", board, env=env) as (proc, log):
            window = Window(box, display, proc)
            lengthen(window)
            run = Answering(receipt, "ssh", window, proc, endpoint, board, requests)
            rows = answer_basics(run, ASKS)
            require(rows == 4, f"{rows} asks remain")
            window.quit()
        relays = [json.loads(line) for line in calls.read_text().splitlines()]
        require([call["args"] for call in relays] == [SSH_ARGS + [SSH_SOCKET_WORDS[None]]],
                f"the viewer ran ssh as {[call['args'] for call in relays]}")
        require(not Path(f"/proc/{relays[0]['pid']}").exists(), "the relay outlived its viewer")
        methods = [request["method"] for request in requests()]
        require(set(methods) == {"events.subscribe", "board.get", "object.update"} and methods.count("events.subscribe") == 1
                and methods.count("object.update") == 3, f"unexpected requests over the relay: {methods}")
        require({row["pid"] for row in map(json.loads, traffic.read_text().splitlines())} == {relays[0]["pid"]},
                "answers did not use the one relay")
        receipt["answers"]["ssh"] = dict(target=SSH_TARGET, relay=relays[0]["args"], requests=methods,
                                         updates=[r for r in requests() if r["method"] == "object.update"],
                                         relays=len(relays), relay_reaped_before_the_viewer_exited=True)


class AnswerSession:
    """One case's private easld with the answer fixture, the wire in front of it, and a viewer on a display of its own,
    tall enough for every ask."""

    def __init__(self, box, viewer, easld, receipt, stack, name):
        self.box, self.easld, self.stack, self.name = box, easld, stack, name
        self.endpoint, self.root = box.scratch / f"{name}-host.sock", box.scratch / f"{name}-board"
        self.root.mkdir()
        self.board = seed(box.home, self.root, ANSWER_CARDS)
        box.identities[self.board] = f"<{name}-board>"
        self.daemon = self.start_host(f"easld-{name}")
        display, self.env = software_display(box, stack, ANSWER_SCREEN)
        # The viewer's own auth file, which `read_back_waits` holds up without holding up the case's own clients.
        self.viewer_env = own_auth(box, self.env, f"{name}-viewer")
        self.wire = LiveWire(box.scratch / f"{name}-viewer.sock", self.endpoint).start(box, stack)
        self.proc, self.log = stack.enter_context(box.child(f"{name}-viewer", viewer, "--socket", self.wire.path,
                                                            "--board", self.board, env=self.viewer_env))
        self.window = Window(box, display, self.proc)
        lengthen(self.window)
        self.run = Answering(receipt, name, self.window, self.proc, self.endpoint, self.board, self.requests)

    def start_host(self, name):
        daemon = self.stack.enter_context(self.box.daemon(name, self.easld, self.endpoint))
        require(rpc(self.endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(self.endpoint, "board.open", root=str(self.root))["board"] == self.board,
                "easld did not open the answer fixture")
        return daemon

    def requests(self):
        return [payload for _, kind, payload in self.wire.records() if kind == "request"]

    def hold_next_read(self):
        """Hold the host's reply to the board.get that an edit elsewhere on the board prompts, so that an answer sent
        now waits its turn behind it."""
        self.wire.gate_next_reply()
        rpc(self.endpoint, "object.update", id="obj_builder", frame=dict(x=40))
        until("a board.get held at the wire", self.proc, lambda: require(
            any(kind == "held" for _, kind, _ in self.wire.records()), "not yet"))


def case_cancel(s):
    """Keys typing for an ask that the host cancels go to no other ask, neither into the note of the draft that takes
    its row nor as a shortcut, until Esc gives them back; only `A` gives that draft the keys."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "a", "Tab")
    run.type("badge")
    run.look("02-badge-note", ASKS, focused=1, picked=-1, note=True, typing=True)
    run.click_row(0)
    run.look("03-a-click-highlights-the-ship", ASKS)
    run.keys("a", "Tab")
    run.type("ship")
    run.look("04-ship-note", ASKS, picked=-1, note=True, typing=True)
    rpc(s.endpoint, "object.update", id="obj_ship", props=dict(status="cancelled"))
    run.look("05-ship-cancelled-mid-note", ASKS - 1, picked=-1, note=True)
    # The rest of what was typed for the ship, its q and h too, and its Enter.
    run.type(" private ship text qh")
    run.keys("Return")
    run.settled(0)
    run.unanswered("obj_badge", "open")
    run.look("06-the-keys-went-nowhere", ASKS - 1, picked=-1, note=True, typing=False)
    # Tab takes a note's keys back to its options, but not out of a note whose ask has gone: `a` and Enter after it
    # still answer nothing.
    run.keys("Tab", "a", "Return")
    run.settled(0)
    run.unanswered("obj_badge", "open")
    run.look("07-tab-a-enter-went-nowhere", ASKS - 1, picked=-1, note=True, typing=False)
    run.keys("Escape", "a", "Return")
    run.answered("obj_badge", option="muted", note="badge")
    run.exact(run.await_updates(1)[0], "obj_badge", 1, option="muted", note="badge")


def case_review(s):
    """An answer composed for a question that the host then changes says so, and the first Enter only keeps it for the
    question as it is now: the next sends it, with the new revision."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    # The host rewords the question and keeps its options, the one picked among them.
    changed = rpc(s.endpoint, "object.update", id="obj_ship", props=dict(question="Cancel the shipment?"))["object"]
    require(changed["rev"] == 2, f"obj_ship is at revision {changed['rev']}")
    run.look("03-question-updated", ASKS, picked=0, review=True)
    run.keys("Return")
    run.look("04-kept-for-the-new-question", ASKS, picked=0)
    run.settled(0)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 2, option="now")


# Longer than X11's delay before a held key repeats, which is 660 ms unless set otherwise.
HOLD_S = 0.85


def changed_under_its_answer(s):
    """Start an answer to the ship, then have the host reword its question: the drawer asks for review."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    changed = rpc(s.endpoint, "object.update", id="obj_ship", props=dict(question="Cancel the shipment?"))["object"]
    require(changed["rev"] == 2, f"obj_ship is at revision {changed['rev']}")
    run.look("03-question-updated", ASKS, picked=0, review=True)


def case_held(s):
    """Return held down long enough to repeat, on an answer whose question changed, only keeps the answer for the
    question as it is now: X11 reports each repeat as a press, but none of them sends. The next press does."""
    run = s.run
    changed_under_its_answer(s)
    run.hold("Return", HOLD_S)
    run.look("04-a-held-enter-only-kept-it", ASKS, picked=0)
    run.settled(0)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 2, option="now")


def case_double(s):
    """A double click on Keep answer keeps the answer once, sends nothing, and leaves the keys with it: the next Enter
    sends it, with the new revision."""
    run = s.run
    changed_under_its_answer(s)
    run.press(0, repeat=2)
    run.look("04-a-double-click-kept-it", ASKS, picked=0)
    run.settled(0)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 2, option="now")


def case_leave(s):
    """Esc leaves a note on its way behind a held read, which goes on: then Esc closes the drawer, and `q` quits."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("on its way")
    s.hold_next_read()
    run.keys("Return")
    run.look("03-sending-behind-a-read", ASKS, focused=2, picked=-1, note=True, typing=True, written=True)
    run.settled(0)
    run.keys("Escape")
    run.look("04-escape-leaves-the-note", ASKS, focused=2, picked=-1, note=True, typing=False, written=True)
    run.keys("Escape")
    quitting = quit_ms(s.window)
    require(quitting < STALLED_QUIT_MS, f"quit took {quitting} ms with a note on its way")
    return dict(quit_ms=quitting)

def case_queued(s):
    """An answer waiting its turn behind a read when the link fails says it was not sent. Once reconnected, Return keeps
    it for the board as the new connection reads it, and the next Return sends it."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    s.hold_next_read()
    run.keys("Return")
    run.look("03-sending-behind-a-read", ASKS, picked=0)
    run.settled(0)
    s.wire.disconnect(away=True)
    run.look("04-unsent", ASKS, picked=0, error=True, stale=True)
    s.wire.back()
    run.keys("r")
    run.look("05-reconnected", ASKS, picked=0, review=True)
    run.keys("Return")
    run.look("06-kept-for-the-board-read-again", ASKS, picked=0)
    run.settled(0)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 1, option="now")


def case_closed(s):
    """An answer waiting its turn when the host closes the board says at once that it was not sent, and is not written
    once the read before it comes. Once the board reopens, Return keeps it for the board as it reopened, and the next
    Return sends it."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    s.hold_next_read()
    run.keys("Return")
    run.look("03-sending-behind-a-read", ASKS, picked=0)
    require(rpc(s.endpoint, "board.close", board=s.board)["board"] == s.board, "easld did not close the board")

    def closed():
        image = s.window.capture()
        # The panel lists nothing of a closed board.
        require(sum(match(rgb, "body") for rgb in image.crop((run.left(), 0, s.window.width, s.window.canvas_height))
                    .getdata()) < 100, "the question is still listed")
        footer(s.window, image, True)

    until("the closed board's questions leave the panel", s.proc, closed)
    s.wire.release()
    run.settled(0)
    require(rpc(s.endpoint, "board.open", root=str(s.root))["board"] == s.board, "easld did not reopen the board")
    run.look("06-reopened", ASKS, picked=0, review=True)
    run.keys("Return")
    run.look("07-kept-for-the-reopened-board", ASKS, picked=0)
    run.settled(0)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 1, option="now")


def case_conflict(s):
    """A conflict reads the board again, with no event to prompt it, and the answer waits for review against the
    question's new revision."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    s.wire.mute_events(True)
    rpc(s.endpoint, "object.update", id="obj_ship", props=dict(question="Ship the answer path today?"))
    run.keys("a", "Return")
    run.exact(run.await_updates(1)[0], "obj_ship", 1, option="now")
    until("a board.get after the refused answer", s.proc, lambda: require(
        reread_after(s.wire.records(), 1), "no board.get since the host refused the answer"))
    run.look("02-conflict-reads-the-board", ASKS, picked=0, review=True)
    run.unanswered("obj_ship", "open")
    run.keys("Return")
    run.look("03-kept-for-the-new-revision", ASKS, picked=0)
    run.settled(1)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(2)[1], "obj_ship", 2, option="now")


def case_restored(s):
    """An answer that the host recorded, on a board then restored with its ask open, can be sent again, once kept for
    the board as restored."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    # The snapshot that would show the ask answered is held, so the drawer still shows it, sent.
    s.wire.gate_next_reply()
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.look("03-sent-waiting-for-the-board", ASKS, picked=0)
    # The host dies, and comes back with the board as it was before the answer.
    s.daemon.kill()
    require(s.daemon.wait(timeout=4) == -signal.SIGKILL, "scratch easld did not exit uncleanly")
    until("viewer notices the lost host", s.proc, lambda: require(
        "board stream failed" in s.log.read_text(), "not yet"))
    require(seed(s.box.home, s.root, ANSWER_CARDS) == s.board, "restored fixture changed the board ID")
    s.daemon = s.start_host(f"easld-{s.name}-restored")
    run.unanswered("obj_ship", "open")
    run.keys("r")
    run.look("04-the-restored-board-has-it-open", ASKS, picked=0, review=True)
    run.keys("a", "Return")
    run.look("05-kept-for-the-restored-board", ASKS, picked=0)
    run.settled(1)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(2)[1], "obj_ship", 1, option="now")


def close_and_reopen(s, cards):
    """The host closes the board, restores it as `cards`, and opens it again: the viewer's connection stays up."""
    require(rpc(s.endpoint, "board.close", board=s.board)["board"] == s.board, "easld did not close the board")
    require(seed(s.box.home, s.root, cards) == s.board, "restored fixture changed the board ID")
    require(rpc(s.endpoint, "board.open", root=str(s.root))["board"] == s.board, "easld did not reopen the board")


def case_reopened(s):
    """An answer waiting its turn when the host closes the board is not sent, even when the board opens again on the
    same connection with another question of the same ID and revision before the wait is over."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    s.hold_next_read()
    run.keys("Return")
    run.look("03-sending-behind-a-read", ASKS, picked=0)
    question = "Roll the answer path back?"
    close_and_reopen(s, [dict(card, props=dict(card["props"], question=question)) if card["id"] == "obj_ship" else card
                         for card in ANSWER_CARDS])
    restored = run.host("obj_ship")
    require((restored["rev"], restored["props"]["question"]) == (1, question), f"unexpected restored ask {restored}")
    s.wire.release()
    run.look("04-not-written-to-the-reopened-board", ASKS, picked=0, review=True)
    run.settled(0)
    run.unanswered("obj_ship", "open")
    require(len([1 for _, kind, _ in s.wire.records() if kind == "connect"]) == 1, "the viewer reconnected")


def case_reopened_sent(s):
    """An answer that the host recorded, on a board that it then closed and opened again restored with the ask open,
    can be sent again over the same connection, once kept for the board as it reopened."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    # The snapshot that would show the ask answered is held, so the drawer still shows it, sent.
    s.wire.gate_next_reply()
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.look("03-sent-waiting-for-the-board", ASKS, picked=0)
    close_and_reopen(s, ANSWER_CARDS)
    run.unanswered("obj_ship", "open")
    s.wire.release()
    run.look("04-the-reopened-board-has-it-open", ASKS, picked=0, review=True)
    run.keys("a", "Return")
    run.look("05-kept-for-the-reopened-board", ASKS, picked=0)
    run.settled(1)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(2)[1], "obj_ship", 1, option="now")
    require(len([1 for _, kind, _ in s.wire.records() if kind == "connect"]) == 1, "the viewer reconnected")


def case_reopened_draft(s):
    """A note composed for an ask, when the host closes the board and opens it again on the same connection with another
    question of the same ID and revision, waits for review: the first Return sends nothing, and the second answers the
    question as it is now."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a", "Tab")
    run.type("for shipping only")
    run.look("02-note", ASKS, picked=0, note=True, typing=True, written=True)
    question = "Cancel the release instead?"
    close_and_reopen(s, [dict(card, props=dict(card["props"], question=question)) if card["id"] == "obj_ship" else card
                         for card in ANSWER_CARDS])
    restored = run.host("obj_ship")
    require((restored["rev"], restored["props"]["question"]) == (1, question), f"unexpected restored ask {restored}")
    run.look("03-question-updated", ASKS, picked=0, note=True, typing=True, written=True, review=True)
    run.keys("Return")
    run.look("04-kept-for-the-new-question", ASKS, picked=0, note=True, typing=True, written=True)
    run.settled(0)
    run.unanswered("obj_ship", "open")
    run.keys("Return")
    run.answered("obj_ship", option="now", note="for shipping only")
    run.exact(run.await_updates(1)[0], "obj_ship", 1, option="now", note="for shipping only")
    require(len([1 for _, kind, _ in s.wire.records() if kind == "connect"]) == 1, "the viewer reconnected")


def answer_reply(lines):
    """The host's reply to the viewer's answer among `lines`, each a kind and a payload, once there is one."""
    replies = [payload for kind, payload in lines if kind == "reply" and payload["id"] == "easl-viewer-answer"]
    require(replies, "the host has not replied to the answer")
    return replies[-1]


def case_reopened_race(s):
    """The review of the answer path held back what the host said to the viewer, in order, while the host closed the
    board and opened it again with the opposite question at the same ID and revision: Return on the answer to the first
    question answered the second. The answer names the opening of the board that it was composed in, so the host
    refuses it, and the question as it reopened stays open. Once the viewer hears all of it, the answer waits for
    review, and goes once kept."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a")
    run.look("02-composed", ASKS, picked=0)
    s.wire.hold_downstream()
    question = "Roll the answer path back?"
    close_and_reopen(s, [dict(card, props=dict(card["props"], question=question)) if card["id"] == "obj_ship" else card
                         for card in ANSWER_CARDS])
    reopened = run.host("obj_ship")
    require((reopened["rev"], reopened["props"]["question"]) == (1, question), f"unexpected reopened ask {reopened}")
    run.keys("Return")
    run.await_updates(1)
    reply = until("the host's reply to the answer, held back", s.proc,
                  lambda: answer_reply(s.wire.downstream_held()))
    props = run.host("obj_ship")["props"]
    require(props["status"] == "open" and "answer" not in props,
            f"the answer to the first question answered the second: {props}")
    require(reply.get("ok") is False and reply["error"]["code"] == "conflict", f"the host took the answer: {reply}")
    released = s.wire.release_downstream()
    run.look("03-reopened-under-the-answer", ASKS, picked=0, review=True)
    run.settled(1)
    run.unanswered("obj_ship", "open")
    run.keys("Return")
    run.look("04-kept-for-the-reopened-board", ASKS, picked=0)
    run.settled(1)
    run.keys("Return")
    run.answered("obj_ship", option="now")
    first, second = run.await_updates(2)
    require(first["params"]["opening"] != second["params"]["opening"], "both answers named the same opening")
    run.exact(second, "obj_ship", 1, option="now")
    require(len([1 for _, kind, _ in s.wire.records() if kind == "connect"]) == 1, "the viewer reconnected")
    return dict(held_back=released, refused=reply["error"])


def case_other_board(s):
    """The review of the answer path opened a second board, whose ID sorts first, holding a copy of the ship's question
    at the same revision, reworded: the answer to the ship answered the copy, and left the ship open. The answer names
    the board that it is for, and goes there alone; and a bare ID that both boards hold is refused."""
    run = s.run
    n = 0
    while board_id(root := s.box.scratch / f"{s.name}-other-{n}") >= s.board:
        n += 1
    root.mkdir()
    copy = "Cancel the release instead?"
    other = seed(s.box.home, root, [dict(card, props=dict(card["props"], question=copy))
                                    for card in ANSWER_CARDS if card["id"] == "obj_ship"])
    s.box.identities[other] = f"<{s.name}-other-board>"
    require(rpc(s.endpoint, "board.open", root=str(root))["board"] == other, "easld did not open the other board")
    require(object_on(s.endpoint, other, "obj_ship")["rev"] == run.host("obj_ship")["rev"] == 1,
            "the copy is not at the ship's revision")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("a", "Return")
    run.await_updates(1)
    until("the host's reply to the answer", s.proc,
          lambda: answer_reply([(kind, payload) for _, kind, payload in s.wire.records()]))
    held = object_on(s.endpoint, other, "obj_ship")["props"]
    require(held["status"] == "open" and "answer" not in held and held["question"] == copy,
            f"the answer to the ship went to the copy on the other board: {held}")
    run.answered("obj_ship", option="now")
    run.exact(run.await_updates(1)[0], "obj_ship", 1, option="now")
    rpc(s.endpoint, "object.update", error="invalid_params", id="obj_ship", props=dict(title="Either"))
    require(object_on(s.endpoint, other, "obj_ship")["props"] == held, "the refused bare ID changed the copy")
    return dict(other_board_sorts_first=other < s.board)


def answer_buttons_at_the_end(s, name):
    """Capture until the drawer shows the highlighted ask's answer buttons, and return the image, the buttons' top and
    bottom, and their spans."""
    def probe():
        image = s.window.capture()
        try:
            note = drawer_state(s.window, image)["note"]
            require(note is not None, "the highlighted ask shows no note")
            top, bottom, spans = s.run.buttons(image, below=note["bottom"] + 2)
        except AssertionError:
            image.save(s.box.out / f"{s.name}-{name}-failed.png")
            raise
        return image, top, bottom, spans

    image, top, bottom, spans = until(name, s.proc, probe)
    image.save(s.box.out / f"{s.name}-{name}.png")
    return image, top, bottom, spans


# The window that the review of the answer path double-clicked Keep answer in: short enough that the drawer scrolls.
SCROLLED_HEIGHT = 500
# How far below the middle of Keep answer the double click lands, and the time between its two presses.
DOUBLE_CLICK_BELOW = 5
DOUBLE_CLICK_MS = 170


def case_double_scrolled(s):
    """In a 960×500 window, with the drawer scrolled to its end on the last ask, a double click on Keep answer keeps the
    answer once: neither button moves when the notice that the question changed goes, the second press takes the keys
    from nothing, and Return then sends the answer with the new revision."""
    run, window = s.run, s.window
    lengthen(window, SCROLLED_HEIGHT)
    run.keys("h")
    until("the drawer", s.proc, lambda: require(drawer_state(window, window.capture()) is not None, "not yet"))
    # Down to the last ask, which scrolls the drawer to it.
    run.keys(*["Down"] * (ASKS - 1), "a")
    gets = len([1 for request in s.requests() if request["method"] == "board.get"])
    changed = rpc(s.endpoint, "object.update", id="obj_last", props=dict(question="Anything else at all?"))["object"]
    require(changed["rev"] == 2, f"obj_last is at revision {changed['rev']}")
    until("the board read again", s.proc, lambda: require(
        len([1 for request in s.requests() if request["method"] == "board.get"]) > gets, "not yet"))
    time.sleep(SETTLE_S)
    # The notice grows the ask's row below the end of the drawer. Down picks the option, and scrolls the drawer to the
    # end of the row, notice and all.
    run.keys("Down")
    time.sleep(SETTLE_S)
    area = (run.left(), 0, window.width, window.canvas_height)
    image, top, bottom, spans = answer_buttons_at_the_end(s, "01-scrolled-to-keep-answer")
    require(amber(image, area) >= 10, "the notice that the question changed is not shown")
    state = drawer_state(window, image)
    rows = state["rows"]
    require(len(rows) < ASKS and state["focused"] == len(rows) - 1,
            f"the drawer is not scrolled to the last ask: {rows}, row {state['focused']} highlighted")
    x, y = sum(spans[0]) // 2, (top + bottom) // 2 + DOUBLE_CLICK_BELOW
    run.click(x, y, repeat=2, delay=DOUBLE_CLICK_MS)
    time.sleep(SETTLE_S)
    image, kept_top, kept_bottom, kept_spans = answer_buttons_at_the_end(s, "02-double-clicked")
    require(amber(image, area) < 10, "the double click did not keep the answer")
    require((kept_top, kept_bottom) == (top, bottom),
            f"Keep answer moved from y={top}–{bottom} to y={kept_top}–{kept_bottom} when the notice went")
    require(kept_spans == spans, f"the buttons moved from x={spans} to x={kept_spans} when Keep answer became Answer")
    run.settled(0)
    run.keys("Return")
    run.answered("obj_last", option="no")
    run.exact(run.await_updates(1)[0], "obj_last", 2, option="no")
    return dict(window=[window.width, window.height], double_click=dict(at=[x, y], apart_ms=DOUBLE_CLICK_MS),
                buttons=dict(before=dict(y=[top, bottom], x=spans),
                             after=dict(y=[kept_top, kept_bottom], x=kept_spans)))


def case_dismiss(s):
    """Dismiss takes a question back once, however fast it is pressed again: a double click, 170 ms apart, leaves the
    question that takes its place as it was, with its own Dismiss under the pointer."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down")
    run.look("01b-badge", ASKS, focused=1)
    top, bottom, spans = run.buttons(run.window.capture())
    x, y = sum(spans[1]) // 2, (top + bottom) // 2
    run.click(x, y, repeat=2, delay=DOUBLE_CLICK_MS)
    run.look("02-dismissed", ASKS - 1, focused=1)
    run.settled(1)
    [update] = run.updates()
    require(update["params"]["id"] == "obj_badge" and update["params"]["props"] == dict(status="cancelled"),
            f"unexpected request: {update}")
    run.unanswered("obj_badge", "cancelled")
    run.unanswered("obj_note", "open")
    return dict(double_click=dict(at=[x, y], apart_ms=DOUBLE_CLICK_MS))


def footer_label(window, image):
    """The bounds of the footer's `Needs you (N) · H`, the one accent text in its right half."""
    inked = [(x, y) for y in range(window.canvas_height, window.height) for x in range(window.width // 2, window.width)
             if match(image.getpixel((x, y)), "selected")]
    require(len(inked) >= 20, "the footer shows no Needs you")
    xs, ys = [x for x, _ in inked], [y for _, y in inked]
    return [min(xs), min(ys), max(xs) + 1, max(ys) + 1]


def case_footer(s):
    """The review of the answer path double-clicked the footer's Needs you, 170 ms apart, with the drawer open: the
    first press closed the drawer, and the second opened it again. A double click is one press there too, so the drawer
    closes and stays closed; a single press later opens it."""
    run, window = s.run, s.window
    # The window runs past the bottom of the screen: at its top, the footer is where the pointer can reach.
    window.xdo("windowmove", "--sync", window.id, 0, 0)
    run.keys("h")
    run.look("01-drawer", ASKS)
    label = footer_label(window, window.capture())
    x, y = (label[0] + label[2]) // 2, (label[1] + label[3]) // 2
    run.click(x, y, repeat=2, delay=DOUBLE_CLICK_MS)
    for name in ("02-double-clicked", "03-still-closed"):
        time.sleep(SETTLE_S)
        image = window.capture()
        image.save(s.box.out / f"{s.name}-{name}.png")
        require(drawer_state(window, image) is None, "a double click on Needs you left the drawer open")
    # Past the double click's interval, a press there opens the drawer again.
    time.sleep(1)
    label = footer_label(window, image)
    run.click((label[0] + label[2]) // 2, (label[1] + label[3]) // 2)
    run.look("04-a-single-press-opens-it", ASKS)
    run.settled(0)
    return dict(double_click=dict(at=[x, y], apart_ms=DOUBLE_CLICK_MS), label=label)


# The review of the answer path found two of six such answers still waiting 450 ms after the close.
CLOSED_UNSENT_MS = 300


def case_closed_six(s):
    """Six answers wait their turn behind a held board.get when the host closes the board: every one says at once that
    it was not sent, while the read is still held, and none is written once it comes."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    s.hold_next_read()
    # The ship and the badge with their recommended options, the note with a note, and the next three with their first
    # options: each sent, and each waiting its turn behind the read.
    run.keys("a", "Return", "Down", "a", "Return", "Down", "a")
    run.type("n")
    run.keys("Return", "Escape", *["Down", "a", "Down", "Return"] * 3)
    time.sleep(SETTLE_S)
    run.settled(0)
    require(rpc(s.endpoint, "board.close", board=s.board)["board"] == s.board, "easld did not close the board")
    # easld announces the close once it has saved the board durably, which the viewer can hear of no sooner: the time is
    # the viewer's own, from the close's reply, polled finely.
    closed = time.monotonic()

    def unsent():
        lines = [line for line in s.log.read_text().splitlines() if line.startswith("answer to obj_")]
        require(len(lines) == 6, f"{len(lines)} of 6 answers said they were not sent: {lines}")
        return lines

    lines = until("every waiting answer unsent", s.proc, unsent, timeout=2, interval=0.005)
    unsent_ms = elapsed(closed)
    require(all(line.endswith("failed: not connected to the host: the answer was not sent") for line in lines),
            f"unexpected outcomes: {lines}")
    require(any(kind == "held" for _, kind, _ in s.wire.records()) and s.wire.held is not None,
            "the read was not held while the answers resolved")
    require(unsent_ms < CLOSED_UNSENT_MS, f"the answers took {unsent_ms} ms to say they were not sent")
    s.wire.release()
    run.settled(0)
    return dict(answers=len(lines), unsent_ms=unsent_ms)


CLIPBOARD_TEXT = "pasted words"
# While the clipboard's owner stalls, a paste must leave the window's keys alone; GPUI's own X11 read holds them for 4 s.
# Esc is timed to the first capture that shows it, and each capture and its check take a few hundred ms. Quit is timed
# after xdotool returns until the viewer exits, with no capture in the way.
STALLED_ESCAPE_MS = 1000
STALLED_QUIT_MS = 50
# How long the viewer's X11 read waits for the clipboard's owner, with some margin.
CLIPBOARD_WAIT_S = 4.3
# How soon, from the first of several pastes that wait on a clipboard owner that has stopped, and that typing then goes
# over, another owner, which answers, takes the clipboard, and a paste of its text and the Save after it reach the host:
# well inside the 4 s that the stopped owner's read may wait from that first paste.
PROMPT_PASTE_S = 2
# How long the viewer takes to hear that the clipboard never took a Cut's text, from an owner that never answers its
# read back: the 2 s that a write has, with some margin.
CUT_REFUSED_S = 2.8
# One data worker, its X connection and its cancellation bell. The ownership watcher is already in the idle baseline.
RAPID_PASTES = 16
PASTE_HANDLES = (1, 2)
# What an idle viewer may take over and above its calm idle, in CPU ms and scheduling slices, per sample.
IDLE_SLACK_MS = 3
IDLE_SLACK_SLICES = 20
# Long enough for a frame the viewer was asked for to be drawn, even on a busy machine.
SETTLE_S = 0.3


def quit_ms(window, *first):
    """Milliseconds from xdotool returning after dispatching `q` until the viewer exits cleanly. The keys `first` go
    just before `q`, in the same dispatch."""
    pidfd = os.pidfd_open(window.process.pid)
    try:
        window.xdo("key", "--delay", 1, *first, "q")
        start = time.monotonic()
        exited = select.select([pidfd], [], [], 5)[0]
        elapsed = (time.monotonic() - start) * 1000
    finally:
        os.close(pidfd)
    require(exited and window.process.wait(timeout=1) == 0, "viewer did not quit cleanly on q")
    return round(elapsed, 1)


def handles(pid):
    """The process's threads and open file descriptors."""
    return len(os.listdir(f"/proc/{pid}/task")), len(os.listdir(f"/proc/{pid}/fd"))


def reading_threads(pid):
    """The process's threads, less its one search of the X11 auth file, which outlives the reads that wait for it while
    `read_back_waits` holds the file."""
    names = []
    for task in os.listdir(f"/proc/{pid}/task"):
        try:
            names.append(Path(f"/proc/{pid}/task/{task}/comm").read_text().strip())
        except (FileNotFoundError, ProcessLookupError):
            pass
    require(names.count("easl-x11-auth") <= 1, f"{names.count('easl-x11-auth')} searches of the auth file at once")
    return len(names) - names.count("easl-x11-auth")


def idle(pid, seconds=.75):
    """The CPU ms and scheduling slices that the process's threads take over `seconds` while nothing is asked of it, from
    /proc/<pid>/task/*/schedstat, over the threads alive at both ends."""
    def sample():
        stats = {}
        for task in os.listdir(f"/proc/{pid}/task"):
            try:
                ns, _, slices = Path(f"/proc/{pid}/task/{task}/schedstat").read_text().split()
            except FileNotFoundError:
                continue
            stats[task] = int(ns), int(slices)
        return stats

    start = sample()
    time.sleep(seconds)
    end = sample()
    both = start.keys() & end.keys()
    return dict(cpu_ms=round(sum(end[t][0] - start[t][0] for t in both) / 1e6, 3),
                slices=sum(end[t][1] - start[t][1] for t in both))


# Prints the window that owns the clipboard, as the X server names it, which asks no owner for anything: an owner that
# has stopped holds it up no more than any other. With a window as `argv[1]`, it first waits, asking every 5 ms, until
# another window owns the clipboard, and fails if none does within 3 s.
SELECTION_OWNER = r"""
import ctypes, sys, time
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ctypes.c_void_p, [ctypes.c_char_p]
x.XInternAtom.restype, x.XInternAtom.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XGetSelectionOwner.restype, x.XGetSelectionOwner.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_ulong]
display = x.XOpenDisplay(None)
if not display:
    sys.exit("no display")
clipboard = x.XInternAtom(display, b"CLIPBOARD", 0)
owner = x.XGetSelectionOwner(display, clipboard)
if len(sys.argv) > 1:
    deadline = time.monotonic() + 3
    while owner in (0, int(sys.argv[1])):
        if time.monotonic() > deadline:
            sys.exit(f"no other window took the clipboard from {sys.argv[1]} within 3 s")
        time.sleep(0.005)
        owner = x.XGetSelectionOwner(display, clipboard)
print(owner)
"""


def selection_owner(s, other=None):
    """The window that owns the clipboard, as SELECTION_OWNER tells it; with `other`, once another window owns it."""
    result = s.box.run(sys.executable, "-c", SELECTION_OWNER, *([] if other is None else [str(other)]), env=s.env)
    require(result.returncode == 0, f"the clipboard's owner: {result.stderr.decode(errors='replace').strip()}")
    return int(result.stdout)


def clipboard_owner(s, text, name="clipboard"):
    """`xclip` owning the clipboard with `text`, and a function that lets it go on once stopped, which the case's stack
    calls too. `name` tells a case's owners apart. It owns the clipboard once the X server names another window than the
    one that owned it before, which asks no owner for anything, so that an owner that has stopped, which may own it till
    then, holds up nothing; only then is its text read back, from it."""
    source = s.box.scratch / f"{s.name}-{name}.txt"
    source.write_text(text, encoding="utf-8")
    before = selection_owner(s)
    owner, _ = s.stack.enter_context(s.box.child(f"{s.name}-{name}", "xclip", "-quiet", "-selection", "clipboard",
                                                 source, env=s.env))

    def resume():
        if owner.poll() is None:
            os.kill(owner.pid, signal.SIGCONT)

    s.stack.callback(resume)
    selection_owner(s, before)
    owns(s, owner, text)
    return owner, resume


def owns(s, owner, text):
    def holds():
        try:
            held = s.box.run("xclip", "-o", "-selection", "clipboard", env=s.env).stdout
        except subprocess.TimeoutExpired:
            # Asked of an owner that has stopped, before this one took the clipboard from it.
            held = None
        require(held == text.encode(), "not yet")

    until("xclip owns the clipboard", owner, holds)


# A client that takes the clipboard, takes it back at once each time another client takes it, and touches `argv[1]` once
# it holds the clipboard, and adds a line to `argv[1]` with `.cleared` after it each time another client took it. How it
# answers a read of the clipboard is `argv[2]`: `silent` never answers, so that whatever the viewer then puts on the
# clipboard, the clipboard does not take, as when a write fails; `refuse` says at once that it holds no such text, with a
# SelectionNotify that names no property; `late` hands over `argv[3]`, which may be what the viewer wrote, then holds
# the X server for `argv[4]` seconds before anything else, so that the reader hears that the text is there in time, but
# the reply to its request for it, the read's last, comes only once the hold ends. `again` holds `argv[3]`, and keeps
# the first read's request without an answer, touching `argv[1]` with `.asked` after it once it has it; once there is a
# file `argv[1]` with `.again` after it, the same window takes the clipboard anew, for `argv[4]`, and once there is one
# with `.answer` after it, it hands `argv[3]` over to that first request. Any other read it answers at once, with
# what it holds then.
CLIPBOARD_TAKER = r"""
import ctypes, os, select, sys, time
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ctypes.c_void_p, [ctypes.c_char_p]
x.XDefaultRootWindow.restype, x.XDefaultRootWindow.argtypes = ctypes.c_ulong, [ctypes.c_void_p]
x.XCreateSimpleWindow.restype = ctypes.c_ulong
x.XCreateSimpleWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
                                  ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_ulong]
x.XInternAtom.restype, x.XInternAtom.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XSetSelectionOwner.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong]
x.XGetSelectionOwner.restype, x.XGetSelectionOwner.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_ulong]
x.XChangeProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int,
                              ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
x.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
x.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
for call in (x.XFlush, x.XGrabServer, x.XUngrabServer, x.XPending, x.XConnectionNumber):
    call.argtypes = [ctypes.c_void_p]


class Selection(ctypes.Structure):
    # XSelectionRequestEvent, as far as SelectionNotify's XSelectionEvent shares it, `owner` aside.
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("owner", ctypes.c_ulong), ("requestor", ctypes.c_ulong),
                ("selection", ctypes.c_ulong), ("target", ctypes.c_ulong), ("property", ctypes.c_ulong),
                ("time", ctypes.c_ulong)]


class Notify(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("requestor", ctypes.c_ulong), ("selection", ctypes.c_ulong),
                ("target", ctypes.c_ulong), ("property", ctypes.c_ulong), ("time", ctypes.c_ulong)]


display = x.XOpenDisplay(None)
if not display:
    sys.exit("no display")
window = x.XCreateSimpleWindow(display, x.XDefaultRootWindow(display), 0, 0, 1, 1, 0, 0, 0)
clipboard = x.XInternAtom(display, b"CLIPBOARD", 0)
mode = sys.argv[2]
# With `again`: what it holds, and the first read's request while it keeps it without an answer.
held, kept, asked = sys.argv[3] if mode == "again" else None, None, False


def take():
    x.XSetSelectionOwner(display, clipboard, window, 0)
    x.XFlush(display)


def answer(request, text=None):
    # With `text`, it hands that over; without, it says that it holds no such text.
    notify = Notify(type=31, send_event=1, display=display, requestor=request.requestor,
                    selection=request.selection, target=request.target, property=0, time=request.time)
    if text is not None:
        text = text.encode()
        # PropModeReplace, 8-bit items of the type the reader asked for.
        x.XChangeProperty(display, request.requestor, request.property, request.target, 8, 0, text, len(text))
        notify.property = request.property
    x.XSendEvent(display, request.requestor, 0, 0, ctypes.byref(notify))
    if mode == "late":
        # In the same flush as the event: the server takes nothing from the reader until the hold ends.
        x.XGrabServer(display)
    x.XFlush(display)
    if mode == "late":
        time.sleep(float(sys.argv[4]))
        x.XUngrabServer(display)
        x.XFlush(display)


def triggered():
    # With `again`, what the files that it looks for ask of it, each once.
    global held, kept
    if held != sys.argv[4] and os.path.exists(sys.argv[1] + ".again"):
        held = sys.argv[4]
        take()
    if kept is not None and os.path.exists(sys.argv[1] + ".answer"):
        answer(kept, sys.argv[3])
        kept = None


take()
if x.XGetSelectionOwner(display, clipboard) != window:
    sys.exit("could not take the clipboard")
open(sys.argv[1], "w").close()
event = (ctypes.c_long * 24)()
while True:
    while mode == "again" and not x.XPending(display):
        triggered()
        select.select([x.XConnectionNumber(display)], [], [], 0.005)
    x.XNextEvent(display, event)
    kind = ctypes.c_int.from_buffer(event).value
    # SelectionClear: another client took the clipboard.
    if kind == 29:
        with open(sys.argv[1] + ".cleared", "a") as cleared:
            cleared.write("taken\n")
        take()
    # SelectionRequest: a client reads the clipboard.
    elif kind == 30 and mode != "silent":
        request = Selection.from_buffer_copy(event)
        if mode == "again" and not asked:
            kept, asked = request, True
            open(sys.argv[1] + ".asked", "w").close()
        else:
            answer(request, sys.argv[3] if mode == "late" else held)
"""


def clipboard_taker(s, name, mode, *args):
    """CLIPBOARD_TAKER in `mode`, with `args`, holding the clipboard, and a function that ends it, which the case's stack
    calls too."""
    ready = s.box.scratch / f"{s.name}-{name}.ready"
    taker, _ = s.stack.enter_context(s.box.child(f"{s.name}-{name}", sys.executable, "-c", CLIPBOARD_TAKER, ready,
                                                 mode, *args, env=s.env))
    until(f"{name} takes the clipboard", taker, lambda: require(ready.exists(), "not yet"))
    return lambda: s.box.stop(taker)


def clipboard_thief(s, name="thief"):
    """A CLIPBOARD_TAKER that never answers a read: a Cut whose read back asks it waits for the 2 s that a write has,
    whether the thief is still there or not."""
    return clipboard_taker(s, name, "silent")


# A clipboard manager, as freedesktop.org's spec has one: it owns CLIPBOARD_MANAGER, then touches `argv[1]`. Asked to
# keep the clipboard's text, as a client that owns it converts CLIPBOARD_MANAGER to SAVE_TARGETS on its way out, it asks
# that client for the text with MULTIPLE, as managers do, naming UTF8_STRING and a property of its own in a property of
# ATOM_PAIRs; it writes what it got, if the answer names its pairs back unrefused, to `argv[1]` with `.saved` after it,
# takes the clipboard, which it serves that text from as UTF8_STRING, and 5 ms later tells the client that it is done,
# naming back the property that the client named, so that the client hears that the clipboard is taken first: long
# after a hold that ended as the clipboard was taken would have dropped its window, and well inside the 20 ms that the
# viewer's close gives its hold. With `argv[2]` `early`, it tells the client that it is done as soon as it is asked, as
# some managers do, then another client of its own reads the clipboard as UTF8_STRING, which it writes to `argv[1]`
# with `.read` after it, and only once that read has its answer does the manager ask with MULTIPLE. With `plasma`, it
# does as with `early`, but tells the client that it is done naming None, as Plasma's manager does before it asks for
# anything, though it goes on to ask with MULTIPLE and take the clipboard all the same. Either way it writes the
# property it named, which says that it kept the text where None would say it did not, to `argv[1]` with `.told` after
# it. It writes each of those files only once it has taken the clipboard and said that it is done, so that no wait on
# the disk holds up the hand-over: a write in the middle of it, held up 37 ms by a busy disk, once outlasted the 20 ms
# that the viewer's close gives it. Xlib's own handler ends it on any X error, as when it tells a client that is gone.
CLIPBOARD_MANAGER = r"""
import ctypes, select, sys, time
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ctypes.c_void_p, [ctypes.c_char_p]
x.XDefaultRootWindow.restype, x.XDefaultRootWindow.argtypes = ctypes.c_ulong, [ctypes.c_void_p]
x.XCreateSimpleWindow.restype = ctypes.c_ulong
x.XCreateSimpleWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
                                  ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_ulong]
x.XInternAtom.restype, x.XInternAtom.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XSetSelectionOwner.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong]
x.XGetSelectionOwner.restype, x.XGetSelectionOwner.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_ulong]
x.XConvertSelection.argtypes = [ctypes.c_void_p] + [ctypes.c_ulong] * 5
x.XChangeProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int,
                              ctypes.c_int, ctypes.c_void_p, ctypes.c_int]
x.XGetWindowProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
                                 ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
                                 ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
                                 ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_void_p)]
x.XFree.argtypes = [ctypes.c_void_p]
x.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
x.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
for call in (x.XFlush, x.XPending, x.XConnectionNumber):
    call.argtypes = [ctypes.c_void_p]


class Request(ctypes.Structure):
    # XSelectionRequestEvent.
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("owner", ctypes.c_ulong), ("requestor", ctypes.c_ulong),
                ("selection", ctypes.c_ulong), ("target", ctypes.c_ulong), ("property", ctypes.c_ulong),
                ("time", ctypes.c_ulong)]


class Notify(ctypes.Structure):
    # XSelectionEvent.
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("requestor", ctypes.c_ulong), ("selection", ctypes.c_ulong),
                ("target", ctypes.c_ulong), ("property", ctypes.c_ulong), ("time", ctypes.c_ulong)]


display = x.XOpenDisplay(None)
if not display:
    sys.exit("no display")
window = x.XCreateSimpleWindow(display, x.XDefaultRootWindow(display), 0, 0, 1, 1, 0, 0, 0)
atom = lambda name: x.XInternAtom(display, name.encode(), 0)
manager, clipboard, save_targets, multiple = map(atom, ["CLIPBOARD_MANAGER", "CLIPBOARD", "SAVE_TARGETS", "MULTIPLE"])
atom_pair, utf8, targets = map(atom, ["ATOM_PAIR", "UTF8_STRING", "TARGETS"])
pairs, saved = atom("EASL_MANAGER_PAIRS"), atom("EASL_MANAGER_SAVED")
ATOM = 4
mode = sys.argv[2:]
# Plasma's manager tells as soon as it is asked, as an early one does, but names None.
early = mode in (["early"], ["plasma"])
if early:
    reader = x.XOpenDisplay(None)
    if not reader:
        sys.exit("no display for the reader")
    reader_window = x.XCreateSimpleWindow(reader, x.XDefaultRootWindow(reader), 0, 0, 1, 1, 0, 0, 0)
    read = atom("EASL_READER_TEXT")


def get(property, client=display, at=window):
    # The window's `property`, which goes: a list of atoms, or bytes; None if it has none.
    kind, form, count, after, data = ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_void_p()
    if x.XGetWindowProperty(client, at, property, 0, 1 << 20, 1, 0, ctypes.byref(kind), ctypes.byref(form),
                            ctypes.byref(count), ctypes.byref(after), ctypes.byref(data)) != 0 or not data.value:
        return None
    try:
        if form.value == 32:
            return list((ctypes.c_ulong * count.value).from_address(data.value))
        return ctypes.string_at(data.value, count.value)
    finally:
        x.XFree(data)


def notify(request, property):
    told = Notify(type=31, send_event=1, display=display, requestor=request.requestor, selection=request.selection,
                  target=request.target, property=property, time=request.time)
    x.XSendEvent(display, request.requestor, 0, 0, ctypes.byref(told))
    x.XFlush(display)


# What the manager writes to `argv[1]` with each suffix after it, once it has taken the clipboard.
records = {}


def done(request, property):
    notify(request, property)
    x.XSync(display, 0)
    records[".told"] = str(property).encode()


def record():
    # In this order: the proof reads `.read` once `.saved` is there.
    for suffix in (".told", ".read", ".saved"):
        if suffix in records:
            with open(sys.argv[1] + suffix, "wb") as out:
                out.write(records.pop(suffix))


def read_clipboard():
    # The reader's answer, b"" if refused or not within 1 s.
    x.XConvertSelection(reader, clipboard, utf8, read, reader_window, 0)
    x.XFlush(reader)
    deadline = time.monotonic() + 1
    answer = (ctypes.c_long * 24)()
    while True:
        while not x.XPending(reader):
            left = deadline - time.monotonic()
            if left <= 0:
                return b""
            select.select([x.XConnectionNumber(reader)], [], [], left)
        x.XNextEvent(reader, answer)
        if ctypes.c_int.from_buffer(answer).value == 31:
            told = Notify.from_buffer_copy(answer)
            return (get(read, reader, reader_window) or b"") if told.property else b""


x.XSetSelectionOwner(display, manager, window, 0)
if x.XGetSelectionOwner(display, manager) != window:
    sys.exit("could not take CLIPBOARD_MANAGER")
open(sys.argv[1], "w").close()
kept, asked = None, None
event = (ctypes.c_long * 24)()
while True:
    x.XNextEvent(display, event)
    kind = ctypes.c_int.from_buffer(event).value
    # SelectionRequest.
    if kind == 30:
        request = Request.from_buffer_copy(event)
        if request.selection == manager and request.target == save_targets:
            asked = request
            if early:
                done(request, 0 if mode == ["plasma"] else request.property)
                records[".read"] = read_clipboard()
            wanted = (ctypes.c_ulong * 2)(utf8, saved)
            x.XChangeProperty(display, window, pairs, atom_pair, 32, 0, wanted, 2)
            x.XConvertSelection(display, clipboard, multiple, pairs, window, request.time)
            x.XFlush(display)
        elif request.selection == clipboard and kept is not None and request.target in (utf8, targets):
            if request.target == utf8:
                given = ctypes.create_string_buffer(kept, len(kept))
                x.XChangeProperty(display, request.requestor, request.property, utf8, 8, 0, given, len(kept))
            else:
                offered = (ctypes.c_ulong * 2)(targets, utf8)
                x.XChangeProperty(display, request.requestor, request.property, ATOM, 32, 0, offered, 2)
            notify(request, request.property)
        else:
            notify(request, 0)
    # SelectionNotify: the answer to MULTIPLE.
    elif kind == 31 and asked is not None:
        answer = Notify.from_buffer_copy(event)
        if answer.selection != clipboard or answer.target != multiple:
            continue
        named = get(pairs) if answer.property == pairs else None
        kept = (get(saved) or b"") if named == [utf8, saved] else b""
        records[".saved"] = kept
        x.XSetSelectionOwner(display, clipboard, window, 0)
        x.XFlush(display)
        if not early:
            time.sleep(0.005)
            done(asked, asked.property)
        asked = None
        record()
"""


# A client that reads the clipboard's TARGETS, TIMESTAMP and SAVE_TARGETS one at a time, then UTF8_STRING and a target
# that no owner offers with MULTIPLE, each into a property of its own, and prints, as JSON, what each answer left in its
# property: its type, format and value, with atoms by name, or null where the answer named no property. Then, at the
# time the owner took the clipboard less one, and at that time, it reads UTF8_STRING; and with MULTIPLE it reads one word
# of type ATOM_PAIR, a pair of type ATOM, pairs of which one names a property that is no atom, and pairs of which one
# names the property that holds the pairs, whose atoms it prints as numbers, with the numbers the owner should name back.
# Then it reads UTF8_STRING a day past the server's time, which it learns from the PropertyNotify of appending nothing
# to a property of its own, at that time, and at CurrentTime; and with MULTIPLE, 65 pairs and 200 pairs, each of
# UTF8_STRING into a property of its own but for one of the 200, which names the property that holds the pairs. With a
# target as `argv[1]`, it only reads that target while it holds the X server for 2.15 s, past the 2 s that the owner has
# to answer, for the server's time just before, which the owner has yet to hear: the owner hears the request at once,
# but the server takes nothing of the owner's until the hold ends. With `current` as `argv[2]`, it reads at CurrentTime
# instead; with `two`, it reads twice, into a property for each, in one request after the other under the one hold. It
# prints what each read got, in the order asked. Then it reads UTF8_STRING for the server's time again.
CLIPBOARD_REQUESTOR = r"""
import ctypes, json, select, sys, time
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ctypes.c_void_p, [ctypes.c_char_p]
x.XDefaultRootWindow.restype, x.XDefaultRootWindow.argtypes = ctypes.c_ulong, [ctypes.c_void_p]
x.XCreateSimpleWindow.restype = ctypes.c_ulong
x.XCreateSimpleWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
                                  ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_ulong]
x.XInternAtom.restype, x.XInternAtom.argtypes = ctypes.c_ulong, [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XGetAtomName.restype, x.XGetAtomName.argtypes = ctypes.c_void_p, [ctypes.c_void_p, ctypes.c_ulong]
x.XConvertSelection.argtypes = [ctypes.c_void_p] + [ctypes.c_ulong] * 5
x.XChangeProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int,
                              ctypes.c_int, ctypes.c_void_p, ctypes.c_int]
x.XGetWindowProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
                                 ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
                                 ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
                                 ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_void_p)]
x.XFree.argtypes = [ctypes.c_void_p]
x.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
x.XSelectInput.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_long]
for call in (x.XFlush, x.XPending, x.XConnectionNumber, x.XGrabServer, x.XUngrabServer):
    call.argtypes = [ctypes.c_void_p]


class Notify(ctypes.Structure):
    # XSelectionEvent.
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("requestor", ctypes.c_ulong), ("selection", ctypes.c_ulong),
                ("target", ctypes.c_ulong), ("property", ctypes.c_ulong), ("time", ctypes.c_ulong)]


class Property(ctypes.Structure):
    # XPropertyEvent.
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("atom", ctypes.c_ulong),
                ("time", ctypes.c_ulong), ("state", ctypes.c_int)]


display = x.XOpenDisplay(None)
if not display:
    sys.exit("no display")
window = x.XCreateSimpleWindow(display, x.XDefaultRootWindow(display), 0, 0, 1, 1, 0, 0, 0)
atom = lambda name: x.XInternAtom(display, name.encode(), 0)
clipboard, multiple, atom_pair, utf8 = map(atom, ["CLIPBOARD", "MULTIPLE", "ATOM_PAIR", "UTF8_STRING"])
ATOM = 4
event = (ctypes.c_long * 24)()


def name(value):
    if not value:
        return None
    text = x.XGetAtomName(display, value)
    try:
        return ctypes.string_at(text).decode()
    finally:
        x.XFree(text)


def get(property, raw=False):
    kind, form, count, after = ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong()
    data = ctypes.c_void_p()
    if x.XGetWindowProperty(display, window, property, 0, 1 << 20, 1, 0, ctypes.byref(kind), ctypes.byref(form),
                            ctypes.byref(count), ctypes.byref(after), ctypes.byref(data)) != 0:
        sys.exit(f"cannot read {name(property)}")
    try:
        if form.value == 32:
            words = (ctypes.c_ulong * count.value).from_address(data.value) if count.value else ()
            value = [word & 0xffffffff for word in words]
            if kind.value in (ATOM, atom_pair) and not raw:
                value = [name(item) for item in value]
        else:
            value = ctypes.string_at(data.value, count.value).decode() if count.value else ""
    finally:
        if data.value:
            x.XFree(data)
    return dict(type=name(kind.value), format=form.value, value=value)


def convert(target, property, at=0, raw=False):
    x.XConvertSelection(display, clipboard, target, property, window, at)
    x.XFlush(display)
    deadline = time.monotonic() + 2
    while True:
        while not x.XPending(display):
            left = deadline - time.monotonic()
            if left <= 0:
                sys.exit(f"no answer to {name(target)}")
            select.select([x.XConnectionNumber(display)], [], [], left)
        x.XNextEvent(display, event)
        if ctypes.c_int.from_buffer(event).value == 31:
            told = Notify.from_buffer_copy(event)
            if told.target == target:
                return get(property, raw) if told.property else None


def paused(target, at, count):
    # `count` reads of `target` for the time `at`, asked at once while the server takes nothing from any other client
    # for 2.15 s: what each got, in the order asked, None where it was refused. Each must have its answer within 1 s
    # after the hold, which ends any wait in the owner that ran out of time while the server was held.
    properties = [atom(f"EASL_PROBE_PAUSED_{n}") for n in range(count)]
    x.XGrabServer(display)
    for property in properties:
        x.XConvertSelection(display, clipboard, target, property, window, at)
    x.XFlush(display)
    time.sleep(2.15)
    x.XUngrabServer(display)
    x.XFlush(display)
    told = []
    deadline = time.monotonic() + 1
    while len(told) < count:
        while not x.XPending(display):
            left = deadline - time.monotonic()
            if left <= 0:
                sys.exit(f"{count - len(told)} of {count} reads of {name(target)} while the server was held had no "
                         "answer")
            select.select([x.XConnectionNumber(display)], [], [], left)
        x.XNextEvent(display, event)
        if ctypes.c_int.from_buffer(event).value == 31:
            notify = Notify.from_buffer_copy(event)
            if notify.target == target:
                told.append(notify.property)
    return [get(property) if property else None for property in told]


def server_time():
    # The server's time now: that of the PropertyNotify for appending nothing to a property of the window.
    clock = atom("EASL_PROBE_CLOCK")
    # PropertyChangeMask, for as long as this takes.
    x.XSelectInput(display, window, 1 << 22)
    # STRING, PropModeAppend.
    x.XChangeProperty(display, window, clock, 31, 8, 2, b"", 0)
    x.XFlush(display)
    deadline = time.monotonic() + 2
    try:
        while True:
            while not x.XPending(display):
                left = deadline - time.monotonic()
                if left <= 0:
                    sys.exit("no PropertyNotify to tell the server's time")
                select.select([x.XConnectionNumber(display)], [], [], left)
            x.XNextEvent(display, event)
            if ctypes.c_int.from_buffer(event).value == 28:
                told = Property.from_buffer_copy(event)
                if told.atom == clock:
                    return told.time & 0xffffffff
    finally:
        x.XSelectInput(display, window, 0)


def many(count, alias_at=None):
    # MULTIPLE with `count` pairs, each of UTF8_STRING into a property of its own but for the one at `alias_at`, if
    # any, which names the property that holds the pairs: what the answer left there, as numbers, the numbers that the
    # owner should name back, with None over that one pair's target, and what each of the other properties holds.
    pairs = atom(f"EASL_PROBE_MANY_{count}")
    properties = [pairs if i == alias_at else atom(f"EASL_PROBE_MANY_{count}_{i}") for i in range(count)]
    asked = [word for property in properties for word in (utf8, property)]
    x.XChangeProperty(display, window, pairs, atom_pair, 32, 0, (ctypes.c_ulong * len(asked))(*asked), len(asked))
    named = convert(multiple, pairs, raw=True)
    named_back = [0 if alias_at is not None and i == 2 * alias_at else word for i, word in enumerate(asked)]
    return dict(named=named, named_back=named_back,
                texts=[get(property) for property in properties if property != pairs])


if len(sys.argv) > 1:
    # A time past any that the owner heard: the server's clock counts in ms.
    time.sleep(0.05)
    how = sys.argv[2] if len(sys.argv) > 2 else None
    got = paused(atom(sys.argv[1]), 0 if how == "current" else server_time(), 2 if how == "two" else 1)
    time.sleep(0.05)
    after = convert(utf8, atom("EASL_PROBE_AFTER_PAUSE"), server_time())
    print(json.dumps(dict(paused=got, after=after)))
    sys.exit()


seen = {target: convert(atom(target), atom(f"EASL_PROBE_{target}"))
        for target in ("TARGETS", "TIMESTAMP", "SAVE_TARGETS")}
text, refused, pairs = atom("EASL_PROBE_TEXT"), atom("EASL_PROBE_REFUSED"), atom("EASL_PROBE_PAIRS")
asked = (ctypes.c_ulong * 4)(utf8, text, atom("EASL_PROBE_UNOFFERED"), refused)
x.XChangeProperty(display, window, pairs, atom_pair, 32, 0, asked, 4)
seen["MULTIPLE"] = convert(multiple, pairs)
seen["text"] = get(text)
stamp = seen["TIMESTAMP"]["value"][0] if seen["TIMESTAMP"] else 1
seen["stale"] = convert(utf8, atom("EASL_PROBE_STALE"), stamp - 1)
seen["on_time"] = convert(utf8, atom("EASL_PROBE_ON_TIME"), stamp)
odd = atom("EASL_PROBE_ODD")
x.XChangeProperty(display, window, odd, atom_pair, 32, 0, (ctypes.c_ulong * 1)(utf8), 1)
seen["odd"] = convert(multiple, odd)
typed, typed_text = atom("EASL_PROBE_TYPED"), atom("EASL_PROBE_TYPED_TEXT")
x.XChangeProperty(display, window, typed, ATOM, 32, 0, (ctypes.c_ulong * 2)(utf8, typed_text), 2)
seen["typed"] = convert(multiple, typed)
seen["typed_text"] = get(typed_text)
# Atoms count up from 1 and the server makes far fewer than this; it is under the 29 bits an atom has.
no_atom = 0x1ffffff0
bad, bad_text = atom("EASL_PROBE_BAD"), atom("EASL_PROBE_BAD_TEXT")
x.XChangeProperty(display, window, bad, atom_pair, 32, 0, (ctypes.c_ulong * 4)(utf8, no_atom, utf8, bad_text), 4)
seen["bad"] = convert(multiple, bad, raw=True)
seen["bad_named_back"] = [0, no_atom, utf8, bad_text]
seen["bad_text"] = get(bad_text)
alias, alias_text = atom("EASL_PROBE_ALIAS"), atom("EASL_PROBE_ALIAS_TEXT")
x.XChangeProperty(display, window, alias, atom_pair, 32, 0, (ctypes.c_ulong * 4)(utf8, alias, utf8, alias_text), 4)
seen["alias"] = convert(multiple, alias, raw=True)
seen["alias_named_back"] = [0, alias, utf8, alias_text]
seen["alias_text"] = get(alias_text)
now = server_time()
seen["server_time"] = now
# A day of ms past it, on the server's clock, which wraps at 32 bits.
seen["future"] = convert(utf8, atom("EASL_PROBE_FUTURE"), (now + 86_400_000) & 0xffffffff)
seen["now"] = convert(utf8, atom("EASL_PROBE_NOW"), now)
seen["current_time"] = convert(utf8, atom("EASL_PROBE_CURRENT_TIME"), 0)
seen["many_65"] = many(65)
seen["many_200"] = many(200, alias_at=130)
print(json.dumps(seen))
"""


def own_auth(box, env, name):
    """`env` for one viewer, with an X11 auth file of its own, a copy of the display's, which `read_back_waits` holds up
    without holding up the other clients on the display."""
    auth = box.scratch / f"{name}.auth"
    shutil.copyfile(env["XAUTHORITY"], auth)
    return dict(env, XAUTHORITY=str(auth))


@contextmanager
def read_back_waits(env):
    """While in the block, each X11 connection that the viewer with `env`, from `own_auth`, sets up waits to read its auth
    file: a connection's setup stalls, as on a host whose auth file is slow to read. The read back of the clipboard
    after a Copy or Cut sets one up, and so does a paste's read. Held past the 2 s that a write has, the read back's
    setup gives up at that deadline, and the viewer hears that the clipboard did not take the text: so a Cut's text
    comes back, whichever client holds the clipboard. Held briefly, it only makes the read back ask later, once another
    client has taken the clipboard back. The connections go on once the block ends: the first to read gets the cookie."""
    auth = Path(env["XAUTHORITY"])
    cookie = auth.read_bytes()
    fifo = auth.with_name(f"{auth.name}.fifo")
    os.mkfifo(fifo, 0o600)
    # Both of its ends, so that a connection opens the file at once and waits in reading it until the cookie is in it.
    held = os.open(fifo, os.O_RDWR)
    try:
        os.replace(fifo, auth)
        yield
    finally:
        spare = auth.with_name(f"{auth.name}.spare")
        spare.write_bytes(cookie)
        os.replace(spare, auth)
        os.write(held, cookie)
        os.close(held)


def case_paste(s):
    """A paste reads the clipboard off the UI thread. While the clipboard's owner stalls, Esc and quit take effect at
    once, and the paste that resolves once the owner goes on lands only in the note it was made in, if it still types.
    Pastes asked for at once share one read, and the viewer idles while they wait."""
    run = s.run
    owner, resume = clipboard_owner(s, CLIPBOARD_TEXT)
    frames = run.receipt["frames"]
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.keys("ctrl+v")
    run.look("03-pasted", ASKS, focused=2, picked=-1, note=True, typing=True, written=True)
    run.keys("Return")
    run.answered("obj_note", note=CLIPBOARD_TEXT)
    rows = ASKS - 1
    run.look("04-the-next-ask", rows, focused=2)

    # Esc leaves a note with no paste waiting, then with one that waits on an owner that has stopped.
    run.keys("a", "Tab")
    run.look("05-typing", rows, focused=2, picked=-1, note=True, typing=True)
    run.keys("Escape")
    run.look("06-escape", rows, focused=2, picked=-1, note=True, typing=False)
    run.keys("Tab")
    run.look("07-typing-again", rows, focused=2, picked=-1, note=True, typing=True)
    os.kill(owner.pid, signal.SIGSTOP)
    run.keys("ctrl+v", "Escape")
    run.look("08-escape-while-the-owner-stalls", rows, focused=2, picked=-1, note=True, typing=False)
    calm, stalled = (frames[f"{s.name}-{name}"]["first_verified_capture_ms"]
                     for name in ("06-escape", "08-escape-while-the-owner-stalls"))
    require(stalled < STALLED_ESCAPE_MS, f"Esc took {stalled} ms behind a stalled paste, against {calm} ms without")
    # Esc ended the stretch of typing that the paste was for, and its read with it. The owner goes on, and answers a
    # read whose window has gone, which xclip takes for an error and exits on: its text lands nowhere, and another owner
    # takes the clipboard. The note typed into again is the user's.
    resume()
    # Another text than the stopped owner's, so that owns() waits for this owner to take the clipboard.
    owner, resume = clipboard_owner(s, CLIPBOARD_TEXT + " again", "clipboard-again")
    time.sleep(0.4)
    run.keys("Tab")
    run.type("typed")
    run.look("09-typed-without-the-late-paste", rows, focused=2, picked=-1, note=True, typing=True, written=True)
    run.keys("Return")
    run.answered("obj_both", note="typed")
    run.exact(run.await_updates(2)[1], "obj_both", 1, note="typed")
    run.look("10-the-next-ask", rows - 1, focused=2)

    # Concurrent pastes share one data worker while the owner is stopped. The viewer stays idle while they wait and
    # after they give up.
    run.keys("a", "Tab")
    run.look("11-typing", rows - 1, focused=2, picked=-1, note=True, typing=True)
    resting, before = idle(s.proc.pid), handles(s.proc.pid)
    os.kill(owner.pid, signal.SIGSTOP)
    asked = time.monotonic()
    run.keys(*["ctrl+v"] * RAPID_PASTES)
    # Each paste says that the note waits for it: idle starts once that is drawn.
    time.sleep(SETTLE_S)
    waiting, during = idle(s.proc.pid), handles(s.proc.pid)
    require(all(now - then <= most for now, then, most in zip(during, before, PASTE_HANDLES)),
            f"{RAPID_PASTES} pastes took threads and descriptors from {before} to {during}")
    # The read gives up and its thread ends, and the note that no longer waits is drawn.
    until("the pastes give up", s.proc, lambda: require(
        time.monotonic() > asked + CLIPBOARD_WAIT_S and handles(s.proc.pid)[0] <= before[0], "not yet"))
    time.sleep(SETTLE_S)
    after, settled = handles(s.proc.pid), idle(s.proc.pid)
    for name, sample in (("waiting", waiting), ("after", settled)):
        require(sample["cpu_ms"] <= resting["cpu_ms"] + IDLE_SLACK_MS
                and sample["slices"] <= 2 * resting["slices"] + IDLE_SLACK_SLICES,
                f"idle {name} the pastes took {sample}, against {resting} before")

    # Quit, with a paste waiting on the stopped owner.
    run.keys("ctrl+v", "Escape", "Escape")
    quitting = quit_ms(s.window)
    require(quitting < STALLED_QUIT_MS, f"quit took {quitting} ms behind a stalled paste")
    return dict(calm_escape_ms=calm, stalled_escape_ms=stalled, stalled_quit_ms=quitting,
                rapid_pastes=dict(threads_fds_before=before, during=during, after=after),
                idle=dict(before=resting, waiting=waiting, after=settled))


def case_order(s):
    """Pastes land where they were asked for in the note, in order, however long the clipboard takes: `A`, two pastes and
    `B`, typed while the clipboard's owner has stopped, answer with `A`, the text twice, then `B`. Until the pastes land,
    Enter sends nothing."""
    run = s.run
    owner, resume = clipboard_owner(s, "[P]")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    os.kill(owner.pid, signal.SIGSTOP)
    run.type("A")
    run.keys("ctrl+v", "ctrl+v")
    run.type("B")
    run.keys("Return")
    run.settled(0)
    resume()
    owns(s, owner, "[P]")
    time.sleep(0.4)
    run.look("03-pasted", ASKS, focused=2, picked=-1, note=True, typing=True, written=True)
    run.keys("Return")
    run.answered("obj_note", note="A[P][P]B")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="A[P][P]B")


def case_leading_edge(s):
    """Text typed at the start of what a waiting paste replaces stays before what the paste brings: `Team`, with `am`
    selected, Ctrl+V while the clipboard's owner has stopped, Left, and `!`. Return sends nothing until the paste lands,
    then answers `Te!X`."""
    run = s.run
    owner, resume = clipboard_owner(s, "X")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("Team")
    run.keys("shift+Left", "shift+Left")
    os.kill(owner.pid, signal.SIGSTOP)
    run.keys("ctrl+v", "Left")
    run.type("!")
    run.keys("Return")
    run.settled(0)
    resume()
    owns(s, owner, "X")
    time.sleep(0.4)
    run.look("03-pasted", ASKS, focused=2, picked=-1, note=True, typing=True, written=True)
    run.keys("Return")
    run.answered("obj_note", note="Te!X")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="Te!X")


def case_cut_waits(s):
    """A Cut keeps its draft waiting until the clipboard says whether it took the text, whatever has the keys: `keep!`,
    `!` cut while the read back that would confirm the write cannot set up its connection, then Tab out of the note and
    Return, which sends nothing. The read back gives up at the 2 s that a write has, so `!` comes back to the note, and
    Return answers `keep!`."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("keep!")
    with read_back_waits(s.viewer_env):
        run.keys("shift+Left", "ctrl+x")
        time.sleep(0.5)
        run.keys("Tab", "Return")
        run.settled(0)
        time.sleep(CUT_REFUSED_S)
    run.look("03-the-cut-came-back", ASKS, focused=2, picked=-1, note=True, typing=False, written=True)
    run.keys("Return")
    run.answered("obj_note", note="keep!")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="keep!")


def case_abandoned_answered(s):
    """A paste whose stretch of typing ends never lands: `B`, Ctrl+V at its start while the clipboard's owner has
    stopped, `B` copied, and Ctrl+V at the start again, which reads what was copied at once and lands at once, as though
    the first had landed when it was asked for. Tab ends the stretch of typing before the owner goes on: the first paste
    never lands, and Return answers `BB`, never with the owner's `Z`."""
    run = s.run
    owner, resume = clipboard_owner(s, "Z")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("B")
    os.kill(owner.pid, signal.SIGSTOP)
    run.keys("Home", "ctrl+v", "shift+End", "ctrl+c", "Home", "ctrl+v")
    # The second paste's read waits for the copy's write, then hands it `B`, which shows at once.
    time.sleep(1)
    run.keys("Tab")
    time.sleep(SETTLE_S)
    resume()
    time.sleep(0.6)
    run.look("03-the-stalled-paste-never-landed", ASKS, focused=2, picked=-1, note=True, typing=False, written=True)
    run.keys("Return")
    run.answered("obj_note", note="BB")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="BB")


# A paste of 128 KiB, in words, with nothing to trim at either end.
LONG_PASTE = ("long paste " * (128 * 1024 // 11 + 1))[:128 * 1024 - 1] + "."


def case_long_paste(s):
    """A 128 KiB paste goes whole, and the window keeps up with it on screen: Esc, Esc and `q` with it in the drawer quit
    within 50 ms."""
    run = s.run
    clipboard_owner(s, LONG_PASTE)
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    # No capture checks the drawer while the long note is in it: a drawer that drew it all would be too tall to.
    run.keys("ctrl+v")
    time.sleep(1)
    s.window.capture().save(s.box.out / f"{s.name}-03-pasted.png")
    run.keys("Return")
    run.answered("obj_note", note=LONG_PASTE)
    run.exact(run.await_updates(1)[0], "obj_note", 1, note=LONG_PASTE)
    run.look("04-the-next-ask", ASKS - 1, focused=2)
    run.keys("a", "Tab")
    run.look("05-typing", ASKS - 1, focused=2, picked=-1, note=True, typing=True)
    run.keys("ctrl+v")
    time.sleep(1)
    # A key that changes the note, so that the drawer must lay it out again, then Esc, Esc and `q`.
    quitting = quit_ms(s.window, "x", "Escape", "Escape")
    require(quitting < STALLED_QUIT_MS, f"quit took {quitting} ms with a 128 KiB note in the drawer")
    return dict(paste_bytes=len(LONG_PASTE.encode()), quit_ms=quitting)


# 40 MiB of one letter, as the review of the answer path pasted it four times before Enter: past the 1 MiB that a note
# holds.
HUGE_PASTE = "a" * (40 << 20)
HUGE_PASTES = 4
# What the window's thread may take, in CPU ms, for each paste to be refused, and for Enter until the answer is on the
# wire or has said that it was not sent: each well inside the 50 ms that would be a stall. And how long Enter may take
# to put the answer on the wire.
HUGE_UI_MS = 25
HUGE_WIRE_MS = 50


def ui_cpu_ms(pid):
    """The CPU ms that the viewer's window thread, its first, has taken so far, from its schedstat."""
    return int(Path(f"/proc/{pid}/task/{pid}/schedstat").read_text().split()[0]) / 1e6


def threads_named(pid, name):
    """How many of the process's threads clipboard.rs named `name`."""
    named = 0
    for task in os.listdir(f"/proc/{pid}/task"):
        try:
            named += Path(f"/proc/{pid}/task/{task}/comm").read_text().strip() == name
        except (FileNotFoundError, ProcessLookupError):
            continue
    return named


def paste_readers(pid):
    """How many of the process's threads read the clipboard for a paste: clipboard.rs names them easl-paste."""
    return threads_named(pid, "easl-paste")


def require_paste_reader(pid, before):
    require(paste_readers(pid) > before, "no data read is in flight")


def huge_pastes(s):
    """Ctrl+V HUGE_PASTES times in the note that types, each once the case's xclip has handed all of HUGE_PASTE over to
    the last paste's read and that read's thread has ended: the CPU ms that the window's thread took for each."""
    pid, spent = s.proc.pid, []
    log = s.box.scratch / f"{s.name}-clipboard.log"

    def served():
        """The requests that xclip has served: it says the number of the next one that it waits for."""
        numbers = re.findall(rb"Waiting for selection request number (\d+)", log.read_bytes())
        return int(numbers[-1]) - 1 if numbers else 0

    for paste in range(1, HUGE_PASTES + 1):
        asked, before = served(), ui_cpu_ms(pid)
        s.run.keys("ctrl+v")
        try:
            until(f"paste {paste}: xclip hands all of it over", s.proc,
                  lambda: require(served() > asked, "not yet"), timeout=CLIPBOARD_WAIT_S)
            until(f"paste {paste}: its read's thread ends", s.proc, lambda: require(not paste_readers(pid), "not yet"))
        except AssertionError:
            s.window.capture().save(s.box.out / f"{s.name}-paste-{paste}-failed.png")
            raise
        time.sleep(SETTLE_S)
        spent.append(round(ui_cpu_ms(pid) - before, 1))
    return spent


def case_huge_paste(s):
    """The review of the answer path pasted 40 MiB of `a` four times and pressed Enter: the note took all of it, the
    window's thread copied it, and the host kept an answer that it could not send back. A note holds at most 1 MiB:
    each paste is refused, in a few ms of the window's thread, and says so, and Enter puts the note as typed on the
    wire within 50 ms."""
    run, pid = s.run, s.proc.pid
    clipboard_owner(s, HUGE_PASTE)
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("kept")
    spent = dict(pastes=huge_pastes(s))
    require(max(spent["pastes"]) <= HUGE_UI_MS, f"the window's thread took {spent['pastes']} ms for 40 MiB pastes")
    run.look("03-too-long-to-paste", ASKS, focused=2, picked=-1, note=True, typing=True, written=True, error=True)
    before = ui_cpu_ms(pid)
    pressed = time.monotonic()
    s.window.xdo("key", "Return")
    while not run.updates():
        require(time.monotonic() < pressed + 5, "the answer never reached the wire")
        time.sleep(0.001)
    wire_ms = elapsed(pressed)
    spent["enter"] = round(ui_cpu_ms(pid) - before, 1)
    run.exact(run.updates()[0], "obj_note", 1, note="kept")
    run.answered("obj_note", note="kept")
    require(spent["enter"] <= HUGE_UI_MS, f"the window's thread took {spent['enter']} ms for Enter")
    require(wire_ms <= HUGE_WIRE_MS, f"Enter took {wire_ms} ms to put the answer on the wire")
    return dict(paste_bytes=len(HUGE_PASTE), pastes=HUGE_PASTES, ui_cpu_ms=spent, enter_to_wire_ms=wire_ms)


def case_huge_paste_offline(s):
    """As in huge_paste, once the connection has ended: the review of the answer path found Enter taking 80 ms of the
    window's thread to copy four such pastes into an answer that could not go. Each paste is refused and Enter says
    that nothing was sent, each in a few ms of the window's thread."""
    run, pid = s.run, s.proc.pid
    clipboard_owner(s, HUGE_PASTE)
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("offline")
    s.wire.disconnect(away=True)
    run.look("03-disconnected", ASKS, focused=2, picked=-1, note=True, typing=True, written=True, stale=True)
    spent = dict(pastes=huge_pastes(s))
    before = ui_cpu_ms(pid)
    run.keys("Return")
    time.sleep(SETTLE_S)
    spent["enter"] = round(ui_cpu_ms(pid) - before, 1)
    require(max(spent["pastes"]) <= HUGE_UI_MS and spent["enter"] <= HUGE_UI_MS,
            f"the window's thread took {spent} ms for 40 MiB pastes and Enter, disconnected")
    run.look("04-not-sent", ASKS, focused=2, picked=-1, note=True, typing=True, written=True, error=True, stale=True)
    run.settled(0)
    run.unanswered("obj_note", "open")
    # Out of the note and the drawer, so that `q` quits.
    run.keys("Escape", "Escape")
    return dict(paste_bytes=len(HUGE_PASTE), pastes=HUGE_PASTES, ui_cpu_ms=spent)


# A line break, then 1 MiB: past what a note holds, though the start that a paste too long to read whole keeps of it,
# its first line, is empty.
BLANK_LINE_PASTE = "\n" + "B" * (1 << 20)


def case_blank_line_paste(s):
    """As the review of r10 found it: a paste of a line break and then 1 MiB, past what a note holds, whose first line,
    all of its start that the read of a paste so long keeps, is empty. The note took it for a paste that brought
    nothing, and said nothing. It says in red that the paste is too long, keeps what was typed, and Enter answers
    that."""
    run = s.run
    clipboard_owner(s, BLANK_LINE_PASTE)
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.type("kept")
    run.keys("ctrl+v")
    run.look("03-too-long-to-paste", ASKS, focused=2, picked=-1, note=True, typing=True, written=True, error=True)
    run.keys("Return")
    run.answered("obj_note", note="kept")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="kept")
    return dict(paste_bytes=len(BLANK_LINE_PASTE))


def case_too_large(s):
    """The review of the answer path sent the host an answer with 40 MiB of note: it kept it, then ended the viewer's
    connection rather than send it the question, and every read of the board after. The host refuses it with
    `too_large` before it changes anything: the board is as it was, the viewer stays connected and reads it, and a
    short note then answers the question."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    before = rpc(s.endpoint, "board.get", board=s.board)
    reply = reply_to(s.endpoint, "object.update", id="obj_note", rev=1,
                     props=dict(status="answered", answer=dict(note=HUGE_PASTE)))
    require(reply is not None, "easld ended the connection rather than answer a 40 MiB note")
    require(reply.get("ok") is False and reply["error"]["code"] == "too_large",
            f"easld answered a 40 MiB note with {str(reply)[:400]}")
    after = rpc(s.endpoint, "board.get", board=s.board)
    require((after["revision"], after["objects"]) == (before["revision"], before["objects"]),
            "the refused update changed the board")

    def reads():
        return len([1 for _, kind, payload in s.wire.records()
                    if kind == "reply" and "objects" in payload.get("result", {})])

    read = reads()
    rpc(s.endpoint, "object.update", id="obj_builder", frame=dict(x=40))
    until("the viewer reads the board again", s.proc, lambda: require(reads() > read, "not yet"))
    run.look("02-still-connected", ASKS)
    require(len([1 for _, kind, _ in s.wire.records() if kind == "connect"]) == 1, "the viewer reconnected")
    run.keys("Down", "Down", "a")
    run.type("short")
    run.keys("Return")
    run.answered("obj_note", note="short")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="short")
    return dict(refused=reply["error"])


def case_abandoned_paste(s):
    """A paste that waits on a stopped clipboard owner, in a note then left, gives up its read at once. Another ask's
    paste, once another program owns the clipboard, reads it anew and lands that program's text at once; and the stopped
    owner's text, when it goes on, lands nowhere."""
    run, pid = s.run, s.proc.pid
    old, resume = clipboard_owner(s, "old-selection", "old-owner")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    before = handles(pid)
    os.kill(old.pid, signal.SIGSTOP)
    run.keys("ctrl+v")
    time.sleep(SETTLE_S)
    reading = handles(pid)
    run.keys("Escape")
    run.look("03-left-the-note", ASKS, focused=2, picked=-1, note=True, typing=False, written=False)
    left = handles(pid)
    run.keys("Down", "a", "Tab")
    run.look("04-another-note", ASKS, focused=3, picked=-1, note=True, typing=True, written=False)
    clipboard_owner(s, "new-selection", "new-owner")
    asked = time.monotonic()
    run.keys("ctrl+v")

    def landed():
        field = drawer_state(s.window, s.window.capture())["note"]
        require(field is not None and field["ink"] >= 10, "not yet")
        return elapsed(asked)

    try:
        landed_ms = until("the new owner's text", s.proc, landed, timeout=0.8)
    except AssertionError:
        landed_ms = None
    # The stopped owner goes on, and hands its text to the read that was asked of it.
    resume()
    time.sleep(0.5)
    run.look("05-pasted", ASKS, focused=3, picked=-1, note=True, typing=True, written=True)
    run.keys("Return")
    run.answered("obj_both", note="new-selection")
    run.exact(run.await_updates(1)[0], "obj_both", 1, note="new-selection")
    require(landed_ms is not None, "the new owner's text waited for the read asked of the stopped owner")
    require(all(now - then <= most for now, then, most in zip(reading, before, PASTE_HANDLES)),
            f"a paste took threads and descriptors from {before} to {reading}")
    require(all(now <= then for now, then in zip(left, before)),
            f"the read for the note that was left still held threads and descriptors: {left}, against {before}")
    until("the new owner's read ends", s.proc, lambda: require(
        all(now <= then for now, then in zip(handles(pid), before)), "not yet"))
    return dict(landed_ms=landed_ms, threads_fds=dict(before=before, reading=reading, left=left, after=handles(pid)))


def case_note(s):
    """Before an answer starts, the highlighted ask shows its note, and a click there starts one that types into it:
    an ask without options, and an ask with them, whose note alone answers it."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down")
    run.look("02-an-ask-without-options", ASKS, focused=2, typing=False, written=False)
    run.click_note()
    run.look("03-a-click-types-into-its-note", ASKS, focused=2, picked=-1, note=True, typing=True)
    run.type("named by mouse")
    run.keys("Return")
    run.answered("obj_note", note="named by mouse")
    run.look("04-an-ask-with-options", ASKS - 1, focused=2, typing=False, written=False)
    run.click_note()
    run.look("05-a-click-types-into-its-note", ASKS - 1, focused=2, picked=-1, note=True, typing=True)
    run.type("just a note")
    run.keys("Return")
    run.answered("obj_both", note="just a note")
    run.exact(run.await_updates(2)[1], "obj_both", 1, note="just a note")


def case_digits(s):
    """While an ask's options are chosen, every digit is the answer's: one past its last option neither picks nor
    zooms."""
    run = s.run
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down")
    run.look("02-badge", ASKS, focused=1)
    run.keys("a")
    before = run.look("03-a-picks-the-recommended", ASKS, focused=1, picked=1)
    run.keys("3", "4", "9")
    time.sleep(0.4)
    after = run.look("04-digits-past-the-options", ASKS, focused=1, picked=1)
    board_area = (0, 0, run.left(), s.window.canvas_height)
    require(ImageChops.difference(before.crop(board_area), after.crop(board_area)).getbbox() is None,
            "a digit past the options changed the board's zoom")
    run.keys("1")
    run.look("05-a-digit-picks", ASKS, focused=1, picked=0)
    run.keys("Return")
    run.answered("obj_badge", option="accent")
    run.exact(run.await_updates(1)[0], "obj_badge", 1, option="accent")


def case_crlf_paste(s):
    """Replace `X` in an answer's `a\\rX\\nb` with a delayed `Y`, then type `!` after it lands.
    Removing `X` briefly joins CR and LF. That temporary line break must not move the caret."""
    run = s.run
    clipboard_owner(s, "a\rX\nb", "note")
    run.keys("h")
    run.look("01-drawer", ASKS)
    run.keys("Down", "Down", "a")
    run.look("02-note", ASKS, focused=2, picked=-1, note=True, typing=True, written=False)
    run.keys("ctrl+v")
    run.look("03-pasted", ASKS, focused=2, picked=-1, note=True, typing=True, written=True)
    owner, resume = clipboard_owner(s, "Y", "late-y")
    os.kill(owner.pid, signal.SIGSTOP)
    run.keys("Left", "Left", "shift+Left", "ctrl+v")
    until("the replacement paste is waiting", s.proc,
          lambda: require(paste_readers(s.proc.pid) == 1, "not yet"))
    resume()
    owns(s, owner, "Y")
    until("the replacement paste has arrived", s.proc,
          lambda: require(paste_readers(s.proc.pid) == 0, "not yet"))
    quiet(s.proc)
    run.type("!")
    run.keys("Return")
    run.answered("obj_note", note="a\rY!\nb")
    run.exact(run.await_updates(1)[0], "obj_note", 1, note="a\rY!\nb")
    return dict(note="a\rY!\nb")


def case_held_find_paste(s):
    """As the review found it: the drawer open on the ship's ask, then `/`, Ctrl+A and Ctrl+V of `badge` over Find's
    query while the clipboard's owner has stopped, and Return held down until well past the paste. The paste landed,
    Find chose the badge's ask and closed, and Return's repeats activated the ship's ask under the drawer's cursor.
    Return stays latched until it comes up: the badge's ask stays selected, the cursor stays on the ship's, and nothing
    is sent."""
    run = s.run
    owner, resume = clipboard_owner(s, "badge", "find-paste")
    run.keys("h")
    run.look("01-drawer", ASKS)
    os.kill(owner.pid, signal.SIGSTOP)
    run.keys("slash")
    run.type("zzz")
    run.keys("ctrl+a", "ctrl+v")
    run.window.xdo("keydown", "Return")
    time.sleep(SETTLE_S)
    resume()
    owns(s, owner, "badge")
    run.window.xdo("sleep", HOLD_S, "keyup", "Return")
    run.look("02-find-chose-the-badge", ASKS)
    time.sleep(SETTLE_S)
    image = run.window.capture()
    state, selected = drawer_state(run.window, image), canvas_outline(image, run.left(), run.window.canvas_height - 116)
    require(state["focused"] == 0 and selected is not None and
            abs((selected[0] + selected[2]) / 2 - run.left() / 2) <= 4,
            f"held Return reached the drawer once Find closed: cursor {state['focused']}, selected {selected}")
    run.settled(0)
    return dict(focused=state["focused"], selected=selected)


# A case for each finding of a review of the answer path, by the name `--answer-case` takes.
ANSWER_CASES = dict(cancel=case_cancel, dismiss=case_dismiss, footer=case_footer, review=case_review,
                    held=case_held, double=case_double, double_scrolled=case_double_scrolled, leave=case_leave,
                    queued=case_queued, closed=case_closed, closed_six=case_closed_six, reopened=case_reopened,
                    reopened_sent=case_reopened_sent, reopened_draft=case_reopened_draft,
                    reopened_race=case_reopened_race, other_board=case_other_board, conflict=case_conflict,
                    restored=case_restored, paste=case_paste, abandoned_paste=case_abandoned_paste, order=case_order,
                    leading_edge=case_leading_edge, cut_waits=case_cut_waits,
                    abandoned_answered=case_abandoned_answered, long_paste=case_long_paste, huge_paste=case_huge_paste,
                    huge_paste_offline=case_huge_paste_offline, blank_line_paste=case_blank_line_paste,
                    too_large=case_too_large, note=case_note,
                    digits=case_digits, crlf_paste=case_crlf_paste, held_find_paste=case_held_find_paste)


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
PERF_PHASES = (("pan-fit", "Home", PERF_PANS), ("zoom-25", "2", PERF_PANS), ("zoom-50", "3", PERF_PANS),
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
# The Prompt's inset and widest from src/composer.rs, its corner from src/style.rs, and how far the shadow of what floats
# reaches at each side, in the proof's 1× captures.
DOCK_INSET, DOCK_WIDEST, FLOAT_RADIUS = 12, 640, 10
SHADOW_SIDE, SHADOW_ABOVE, SHADOW_BELOW = 60, 48, 72


def dock_span(width):
    """The left and right of the Prompt, centered in a canvas of `width`."""
    left = max(DOCK_INSET, (width - DOCK_WIDEST) // 2)
    return left, width - left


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
        if kind == "html":
            # A page, as an HTML tile needs, drawn from no random choice so that the layout stays the same.
            props["html"] = "<p>Perf fixture</p>"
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


def perf_grid_mask(width, height, camera):
    zoom, dx, dy = camera
    period = 40 * zoom
    while period < 16:
        period *= 2
    if period > 40 * zoom and period > 16:
        period /= 2

    def bars(horizontal, extent, origin):
        mask = Image.new("L", (width, height))
        draw = ImageDraw.Draw(mask)
        center = origin % period - period
        while center < extent + 1.5:
            # The antialiased horizontal kernel can cover a third pixel at fractional phase.
            radius = 2.25 if horizontal else 1.5
            lo = math.ceil(center - radius - .5)
            hi = math.floor(center + radius - .5)
            draw.rectangle((lo, 0, hi, height - 1) if horizontal else (0, lo, width - 1, hi), fill=255)
            center += period
        return mask

    return ImageChops.multiply(bars(True, width, dx), bars(False, height, dy))


class PerfBoard:
    """Where the viewer must draw the perf board under each camera, as `Camera` in src/model.rs places it.

    A camera is (zoom, x, y): board point (bx, by) lands on canvas pixel (bx × zoom + x, by × zoom + y).
    Outside the Prompt dock and drawing toolbar, check the backdrop, the tile interiors and color samples,
    and ink on each straight arrow whose route has a visible sample clear of the tiles.
    """

    def __init__(self, objects):
        self.frames = [(o["type"] == "arrow", *(o["frame"][key] for key in "xywh")) for o in objects]
        self.tiles = [tuple(o["frame"][key] for key in "xywh") for o in objects if o["type"] not in ("arrow", "group")]
        self.arrows = [(o["id"], o["props"]["from"]["point"], o["props"]["to"]["point"]) for o in objects
                       if o["type"] == "arrow" and all("point" in o["props"].get(end, {}) for end in ("from", "to"))]
        self.views = {}

    def fit(self, window):
        """The camera on Home: all of the board, as large as it fits in `board_room`, at most at 100%, and centered."""
        frames = [frame[1:] for frame in self.frames if not frame[0]] or [frame[1:] for frame in self.frames]
        self.left, self.top = (min(frame[index] for frame in frames) for index in (0, 1))
        self.wide = max(x + w for x, _, w, _ in frames) - self.left
        self.high = max(y + h for _, y, _, h in frames) - self.top
        top, bottom = board_room(window)

        def inner(extent):
            return extent - min(48., extent / 2)

        zoom = min(inner(window.width) / self.wide, inner(bottom - top) / self.high, 1.)
        return (zoom, window.width / 2 - (self.left + self.wide / 2) * zoom,
                (top + bottom) / 2 - (self.top + self.high / 2) * zoom)

    def opens(self, window):
        """The camera on a first visit: all of a board that fits at 50% or more, or else its first tile at 75%."""
        camera = self.fit(window)
        if camera[0] >= .5:
            return camera
        x, y, w, h = min(self.tiles, key=lambda frame: (frame[1], frame[0]))

        def axis(start, length, tile, side, first, extent):
            start, room = start + 24, length - 48
            if extent * .75 <= room:
                return start + (room - extent * .75) / 2 - first * .75
            place = start - tile * .75 + max((room - side * .75) / 2, 0)
            return min(max(place, start + room - (first + extent) * .75), start - first * .75)

        top, bottom = board_room(window)
        return .75, axis(0, window.width, x, w, self.left, self.wide), axis(top, bottom - top, y, h, self.top, self.high)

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

    def view(self, window, camera, dock_top, toolbar):
        key = window.width, window.canvas_height, camera, dock_top, toolbar
        if key not in self.views:
            self.views[key] = self.draw(*key)
        return self.views[key]

    def draw(self, width, height, camera, dock_top, toolbar):
        zoom, dx, dy = camera
        painted, drawn = Image.new("L", (width, height)), Image.new("L", (width, height))
        fill, cover = ImageDraw.Draw(painted), ImageDraw.Draw(drawn)
        colors = []
        arrow_bounds = []
        for arrow, x, y, w, h in self.frames:
            # The viewer draws an arrow's route inside its frame, at least 1 px wide and high; its head and the edge of
            # its stroke reach up to PERF_ARROW_REACH past it.
            least, reach = (1, PERF_ARROW_REACH) if arrow else (0, 0)
            x, y, w, h = x * zoom + dx, y * zoom + dy, max(w * zoom, least), max(h * zoom, least)
            if x >= width or y >= height or x + w <= 0 or y + h <= 0:
                continue
            # Pixel (i, j) has its center at (i + .5, j + .5).
            bounds = (math.floor(x - PERF_INSET - reach - .5) + 1, math.floor(y - PERF_INSET - reach - .5) + 1,
                      math.ceil(x + w + PERF_INSET + reach - .5) - 1, math.ceil(y + h + PERF_INSET + reach - .5) - 1)
            if arrow:
                arrow_bounds.append(bounds)
                continue
            cover.rectangle(bounds, fill=255)
            # `radius` in src/viewer.rs rounds each corner of a titled tile by up to 8 board units. A tile too small or
            # far out for its title is square.
            titled = zoom >= BODY_ZOOM and w >= 64 * zoom and h >= 20 * zoom
            radius = min(8 * zoom, w / 2, h / 2) if titled else 0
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
                # Terminal controls can reach the right edge. Sample above the header text and buttons.
                samples.append(((x + w - 6, y + 2), "header"))
            for point, color in samples:
                point = tuple(map(math.floor, point))
                if 0 <= point[0] < width and 0 <= point[1] < height:
                    colors.append((point, color))
        bottom = height - DOCK_INSET
        (left, right), radius = dock_span(width), FLOAT_RADIUS
        right -= 1
        # Include GPUI's half-pixel of antialiasing beyond the rounded border, not the exposed corners.
        dock_rows = {}
        for row in range(dock_top, bottom):
            into = max(radius - (row - dock_top + .5), radius - (bottom - row - .5), 0)
            inset = max(0, math.ceil(radius - .5 - math.sqrt((radius + .5)**2 - into**2)))
            dock_rows[row] = (left + inset, right - inset)
            span = (left + inset, row, right - inset, row)
            fill.rectangle(span, fill=0)
            cover.rectangle(span, fill=255)
        colors = [((x, y), color) for (x, y), color in colors
                  if y not in dock_rows or not dock_rows[y][0] <= x <= dock_rows[y][1]]
        shaded = (left - SHADOW_SIDE, dock_top - SHADOW_ABOVE, right + SHADOW_SIDE, height)
        fill.rectangle(shaded, fill=0)
        cover.rectangle(shaded, fill=255)
        colors = [((x, y), color) for (x, y), color in colors
                  if not (shaded[0] <= x <= shaded[2] and y >= shaded[1])]
        if toolbar:
            fill.rectangle(toolbar, fill=0)
            cover.rectangle(toolbar, fill=255)
            x0, y0, x1, y1 = toolbar
            colors = [((x, y), color) for (x, y), color in colors if not (x0 <= x <= x1 and y0 <= y <= y1)]
        arrows = []
        for id, (ax, ay), (bx, by) in self.arrows:
            steps = max(2, math.ceil(max(abs(bx - ax), abs(by - ay)) * zoom))
            for step in range(1, steps):
                x = math.floor((ax + (bx - ax) * step / steps) * zoom + dx)
                y = math.floor((ay + (by - ay) * step / steps) * zoom + dy)
                spot = (x - 1, y - 1, x + 2, y + 2)
                if 1 <= x < width - 1 and 1 <= y < height - 1 and not drawn.crop(spot).getbbox():
                    arrows.append((id, spot))
                    break
        for bounds in arrow_bounds:
            cover.rectangle(bounds, fill=255)
        bare = ImageChops.invert(drawn)
        counts = painted.histogram()[255], bare.histogram()[255]
        require(min(counts) >= 1000, f"camera {camera} shows too few tile or backdrop pixels to check: {counts}")
        return painted, bare, colors, arrows, perf_grid_mask(width, height, camera)

    def check(self, window, camera):
        """A capture of `window` that shows the board under `camera`."""
        image = window.capture()
        top = prompt_dock_top(image, window.canvas_height)
        pixels = image.load()
        # The toolbar at 100%, and its shadow.
        center = window.width // 2
        toolbar = None
        if match(image.getpixel((center - 98, 31)), "floating"):
            toolbar = (center - 103 - SHADOW_SIDE, 0, center + 103 + SHADOW_SIDE, 50 + SHADOW_BELOW)
        painted, bare, colors, arrows, grid = self.view(window, camera, top, toolbar)
        canvas = image.crop((0, 0, window.width, window.canvas_height))
        red, green, blue = ImageChops.difference(canvas, Image.new("RGB", canvas.size, COLORS["background"])).split()
        backdrop = ImageChops.lighter(ImageChops.lighter(red, green), blue).point(lambda v: 255 if v <= 4 else 0)
        hidden = ImageChops.multiply(painted, backdrop)
        gray = canvas.getchannel("R").point(lambda v: 255 if v <= 0x30 else 0)
        for channel in ("G", "B"):
            unequal = ImageChops.difference(canvas.getchannel("R"), canvas.getchannel(channel))
            gray = ImageChops.multiply(gray, unequal.point(lambda v: 0 if v else 255))
        backdrop = ImageChops.lighter(backdrop, ImageChops.multiply(grid, gray))
        stray = ImageChops.multiply(bare, ImageChops.invert(backdrop))
        hidden, stray = hidden.histogram()[255], stray.histogram()[255]
        wrong = [f"{color} at {point} is {pixels[point]}" for point, color in colors
                 if not match(pixels[point], color)]
        missing = [id for id, spot in arrows if backdrop.crop(spot).getextrema()[0] == 255]
        require(not (hidden or stray or wrong or missing),
                f"capture is not the board at zoom {camera[0]:g}, offset ({camera[1]:.1f}, {camera[2]:.1f}): "
                f"{hidden} tile pixels show backdrop, {stray} backdrop pixels show paint, {len(wrong)} of "
                f"{len(colors)} tile colors differ{'; first ' + wrong[0] if wrong else ''}"
                f"{'; missing arrow ink: ' + ', '.join(missing) if missing else ''}")
        return image


class TestPerfCheckpoint(unittest.TestCase):
    def test_only_the_dock_can_hide_board_ink(self):
        camera = (1., 0., 0.)
        layout = PerfBoard([
            card("left", "note", (14, 22, 72, 144), 1, 1),
            card("right", "terminal", (108, 30, 70, 60), 2, 1),
            card("arrow", "arrow", (86, 60, 22, 0), 3, 1,
                 **{"from": {"point": [86, 60]}, "to": {"point": [108, 60]}}),
        ])
        image = Image.new("RGB", (200, 200), COLORS["background"])
        draw = ImageDraw.Draw(image)
        for x, y, w, h in [(14, 22, 72, 144), (108, 30, 70, 60)]:
            draw.rounded_rectangle((x, y, x + w - 1, y + h - 1), 8, fill=COLORS["body"])
            draw.rectangle((x + 5, y + 2, x + w - 6, y + 24), fill=COLORS["header"])
        draw.line((86, 60, 107, 60), fill=COLORS["outline"])
        image.putpixel((174, 42), (154, 154, 154))  # The Restart label can reach the old header probe.
        for row, inset in enumerate((6, 4, 3, 2, 1, 1)):
            for y in (120 + row, 191 - row):
                draw.line((12 + inset, y, 187 - inset, y), fill=COLORS["edge" if row == 0 else "panel"])
        draw.rectangle((12, 126, 187, 185), fill=COLORS["panel"])
        window = SimpleNamespace(width=200, canvas_height=200, capture=lambda: image)
        layout.check(window, camera)
        for wrong_camera in ((1., 2., 0.), (1., 0., 2.), (1.02, 0., 0.)):
            with self.subTest(camera=wrong_camera), self.assertRaisesRegex(AssertionError, "capture is not the board"):
                layout.check(window, wrong_camera)
        original = image
        for point, color, error in [
            ((16, 120), "background", "1 tile pixels show backdrop"),  # Exposed rounded dock corner.
            ((12, 120), "outline", "1 backdrop pixels show paint"),
            ((100, 192), "outline", "1 backdrop pixels show paint"),
            ((174, 86), "header", "first body"),
            ((172, 32), "body", "first header"),
        ]:
            with self.subTest(point=point), self.assertRaisesRegex(AssertionError, error):
                image = original.copy()
                image.putpixel(point, COLORS[color])
                layout.check(window, camera)
        image = original
        draw.line((86, 60, 107, 60), fill=COLORS["background"])
        with self.assertRaisesRegex(AssertionError, "missing arrow ink: arrow"):
            layout.check(window, camera)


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
        self.camera = self.layout.opens(self.window)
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
    """Every viewer opens the board, fits it and pans at that zoom, zooms to each preset and pans again, then cycles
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
        viewer.begin("open", f"{laps} launches", launch_cpu_ms=launches)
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
        checkpoint="after each launch, key, and drag, a capture at the expected camera. "
                   "Outside the Prompt dock and drawing toolbar, "
                   f"tile interiors ({PERF_INSET} px from edges, {PERF_CORNER_INSET} px from rounded corners) "
                   "must be painted, pixels clear of tiles and arrows must be backdrop, and body, header, and "
                   "visible arrow ink samples must match",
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
        # Its HTML tiles stay bare: a browser's still would come at a moment of its own.
        viewer_env = dict(viewer_env, EASL_BROWSER="/nonexistent/browser")
        manifest["lavapipe_threads"] = int(display["LP_NUM_THREADS"])
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root)) == dict(board=board, root=str(root), objects=len(cards)),
                "easld did not open the perf fixture")
        snapshot = rpc(endpoint, "board.get", board=board)
        require(fields(snapshot) == fields(dict(board=board, root=str(root), revision=REVISION, objects=cards)),
                "easld did not load the perf fixture unchanged")
        layout = PerfBoard(snapshot["objects"])
        # Each launch must fit, not restore the camera saved by the preceding run.
        command = (viewer, "--socket", endpoint, "--board", board, "--no-recent")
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


# The board switcher as src/switcher.rs draws it: a panel at most SWITCHER_WIDTH wide, centered, with its top edge
# SWITCHER_TOP below the window's, over a scrim that darkens the rest of the window, the footer included.
SWITCHER_TOP = 56
SWITCHER_WIDTH = 480
# Two boards with the same ask, obj_ship, at the same revision, each recommending another option. Their layouts differ,
# so that a capture shows which board the viewer draws, and under which camera.
SWITCHER_CARDS = {
    "alpha": [
        card("obj_alpha", "note", (0, 0, 420, 260), 1, 1, title="Alpha", markdown="The first board"),
        ask("obj_ship", (520, 0, 460, 260), "Ship from alpha?", [("now", "Ship now", None), ("later", "Later", None)],
            "now", title="Ship", asker={"name": "Switcher"}),
    ],
    "beta": [
        card("obj_beta", "note", (0, 0, 300, 700), 1, 1, title="Beta", markdown="The second board"),
        ask("obj_ship", (400, 440, 460, 260), "Ship from beta?", [("now", "Ship now", None), ("later", "Later", None)],
            "later", title="Ship", asker={"name": "Switcher"}),
    ],
}
# Boards that open late in the journey, enough that the switcher's list scrolls.
SWITCHER_FILLERS = 10
# All that the viewer may send while it browses and switches boards, and the events of the whole host that its one
# subscription asks for.
SWITCHER_READS = {"events.subscribe", "board.list", "board.get"}
SWITCHER_EVENTS = {"object.created", "object.updated", "object.deleted", "board.closed", "board.opened", "client.changed",
                   "composer.returned", "composer.submitted"}
# Where `message` in src/viewer.rs draws the canvas's notice, such as the empty host's.
NOTICE = (24, 24, 600, 116)


def scrimmed(window, image):
    """Whether the switcher's scrim darkens the window: the footer's lower left corner, otherwise its panel color."""
    return max(image.getpixel((4, window.height - 4))) <= COLORS["panel"][0] - 4


def switcher_state(window, image):
    """The open board switcher's panel, its filter, and its rows top to bottom as drawn, with the row the cursor is on
    and those that say Active; None when it is closed.

    Along the panel's padded edges, the filter is the first full-width run of panel color 20 px or taller, and the row
    with the cursor the one of highlight color. The other rows have no fill: they are as tall, 4 px apart, and are
    there where their first line has text. Active is the one text at a row's right end brighter than muted text.
    """
    if not scrimmed(window, image):
        return None
    # In the panel's top padding, below its rounded corners.
    center, y = window.width // 2, SWITCHER_TOP + 11

    def edge(x, y, dx, dy):
        """The first point from (x, y) along (dx, dy) that is not the panel's fill."""
        while 0 < x < window.width - 1 and 0 < y < window.height - 1 and match(image.getpixel((x, y)), "floating"):
            x, y = x + dx, y + dy
        return x, y

    require(match(image.getpixel((center, y)), "floating"), f"no switcher panel at {(center, y)}")
    left, right, top = edge(center, y, -1, 0)[0], edge(center, y, 1, 0)[0], edge(center, y, 0, -1)[1]
    # Clear of the rounded corner and left of the panel's content.
    bottom = edge(left + 11, y, 0, 1)[1]
    for point in ((left, y), (right, y), (center, top), (left + 11, bottom)):
        require(match(image.getpixel(point), "edge"), f"the switcher's edge at {point} is {image.getpixel(point)}")
    require(abs((left + right + 1) / 2 - window.width / 2) <= 1.5 and right + 1 - left <= SWITCHER_WIDTH and
            abs(top - SWITCHER_TOP) <= 1, f"the switcher's panel spans {(left, top, right, bottom)}")
    runs, start, kind = [], None, None
    for row in range(top + 1, bottom + 1):
        a, b = (image.getpixel((x, row)) for x in (left + 16, right - 16))
        now = next((name for name in ("panel", "focus") if match(a, name) and match(b, name)), None)
        if now != kind:
            if kind is not None and row - start >= 20:
                runs.append((start, row, kind))
            start, kind = row, now
    require(runs and runs[0][2] == "panel" and 26 <= runs[0][1] - runs[0][0] <= 34,
            f"the switcher shows no filter under its heading: {runs}")
    lit = [(row_top, row_bottom) for row_top, row_bottom, kind in runs if kind == "focus"]
    require(len(lit) <= 1, f"more than one row is highlighted: {lit}")
    rows, focused = list(lit), []
    if lit:
        height = lit[0][1] - lit[0][0]

        def listed(row_top):
            """Whether the row from `row_top` shows its first line, which no button is over."""
            line = (left + 20, row_top + 3, right - 20, row_top + min(height, 20))
            return (runs[0][1] < row_top < bottom - 20 and match(image.getpixel((left + 18, row_top + height // 2)), "floating")
                    and bright_pixels(image, line) >= 3)

        while listed(rows[0][0] - height - 4):
            rows.insert(0, (rows[0][0] - height - 4, rows[0][0] - 4))
        focused = [len(rows) - 1]
        while listed(rows[-1][1] + 4):
            rows.append((rows[-1][1] + 4, min(rows[-1][1] + 4 + height, bottom)))
    lit = [sum(min(rgb) >= 0xc0 for rgb in image.crop((right - 77, row_top, right - 13, row_bottom)).getdata())
           for row_top, row_bottom in rows]
    return dict(panel=[left, top, right + 1, bottom + 1], filter=list(runs[0][:2]),
                rows=[[row_top, row_bottom] for row_top, row_bottom in rows],
                focused=focused[0] if focused else None, active=[index for index, ink in enumerate(lit) if ink >= 4],
                active_ink=lit)


def tab_chips(window, image):
    """The board tabs up to the + after them, as (color, left, right): the active one by its fill, and any other, which
    has none, by its title and the 8 px at each side."""
    top = window.canvas_height + 7
    if not match(image.getpixel((4, top - 4)), "panel"):
        return
    inked = runs([any(not match(image.getpixel((x, y)), "panel") for y in range(top, top + 18))
                  for x in range(window.width * 2 // 3)], bool)
    spans = []
    for left, right in inked:
        # A dot can be 8 px behind its title, and so is the +, which is wider, behind the last tab.
        if spans and left - spans[-1][1] < (9 if right - left <= 8 else 8):
            spans[-1][1] = right
        else:
            spans.append([left, right])
    for left, right in spans:
        # The Prompt's shadow can be on it.
        fill = image.getpixel((left + 6, top + 1))
        if shaded(fill, "raised") and not match(fill, "panel"):
            yield COLORS["raised"], left, right
        elif right - left < 14:
            return
        else:
            yield COLORS["panel"], left - 8, right + 8


def active_tab(window, image):
    tab = next(((left, right) for color, left, right in tab_chips(window, image)
                if color == COLORS["raised"]), None)
    require(tab, "the footer shows no active tab")
    left, right = tab
    return [left, window.canvas_height + 6, right, window.canvas_height + 26]


def status_ink(window, image):
    """Count the empty-host status ink, after + and before the host label."""
    pixels = image.crop((44, window.canvas_height + 1, 175, window.canvas_height + 24)).getdata()
    return sum(min(rgb) >= 0xc0 for rgb in pixels), sum(min(rgb) >= 0x80 for rgb in pixels)


def identical(a, b):
    return a.size == b.size and ImageChops.difference(a, b).getbbox() is None


def switcher_reads(requests, boards):
    """Require that `requests` are only the switcher's reads, scoped as the viewer scopes them: a subscription to the
    whole host's live events, board lists without parameters, and each board.get naming one of `boards`."""
    for request in requests:
        method, params = request["method"], request.get("params") or {}
        require(method in SWITCHER_READS, f"the viewer sent more than reads: {request}")
        if method == "events.subscribe":
            require(set(params) == {"events"} and sorted(params["events"]) == sorted(SWITCHER_EVENTS),
                    f"the viewer did not subscribe to the whole host's live events: {request}")
        elif method == "board.list":
            require(not params, f"the viewer's board list carries parameters: {request}")
        else:
            require(set(params) == {"board", "viewer"} and params["board"] in boards
                    and params["viewer"].startswith("vw_"), f"the viewer read another board: {request}")


def listing(rows):
    """The boards of a board.list that the switcher may list, in the host's order: open, local, and not archived."""
    return [row["board"] for row in rows
            if row.get("open") and not row.get("archived") and not row.get("remote") and not row.get("closed")]


def prove_switcher(box, viewer, easld, receipt, save):
    """Start the viewer without --board on a host with no open board, then switch among the boards that open there from
    the board switcher, in the same window: the empty host's neutral notice and R on it, discovery by another viewer
    once boards are open, the footer's pill, B and Ctrl+Shift+O, filters by title and ID, keys and clicks that move the
    cursor, switch, dismiss, or do neither, each board's camera kept, a list long enough to scroll, an edit on the
    board shown and one on the other, and keys that a draft answer keeps. A closed board and an archived one are never
    listed. Every switch goes over the one connection that R made, and the viewer sends nothing but events.subscribe,
    board.list and board.get: it changes no board, not even the ask of one ID on both boards that it composed an
    answer to on one of them before it left. Return after a paste into the filter waits for it, then switches to the
    board that the pasted filter matches, also when the paste lands before the host has listed its boards."""
    endpoint, proxy = box.scratch / "easl.sock", box.scratch / "viewer.sock"
    boards, roots, snapshots = {}, {}, {}

    def board_at(name, root, cards):
        root.mkdir()
        roots[name], boards[name] = root, seed(box.home, root, cards)
        box.identities[boards[name]] = f"<{name}>"

    for name, cards in SWITCHER_CARDS.items():
        board_at(name, box.scratch / name, cards)
    alpha, beta = boards["alpha"], boards["beta"]
    # A closed board and an archived one whose IDs sort before alpha's and beta's, so that the host lists them first.
    for name in ("closed", "archived"):
        n = 0
        while board_id(root := box.scratch / f"{name}-{n}") >= min(alpha, beta):
            n += 1
        board_at(name, root, [card(f"obj_{name}", "note", (0, 0, 300, 200), 1, 1, title=name, markdown="")])
    fillers = [f"filler-{n}" for n in range(SWITCHER_FILLERS)]
    for name in fillers:
        board_at(name, box.scratch / name,
                 [card("obj_filler", "note", (0, 0, 300, 200), 1, 1, title="Filler", markdown="")])

    def catalog():
        return [(row["board"], row["open"], row["archived"], row["objects"])
                for row in rpc(endpoint, "board.list")["boards"]]

    with ExitStack() as stack:
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(not listing(rpc(endpoint, "board.list")["boards"]), "the host has an open board before the journey")
        display, viewer_env = software_display(box, stack)
        wire = LiveWire(proxy, endpoint).start(box, stack)
        stats = receipt["viewers"]["switcher"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("switcher-viewer", viewer, "--socket", proxy, env=viewer_env))
        window = Window(box, display, proc)
        # The board lists the viewer has asked for: one as each connection begins, and one each time the switcher opens.
        lists = 1

        def requests(method=None):
            return [(link, payload) for link, kind, payload in wire.records()
                    if kind == "request" and method in (None, payload["method"])]

        def answered(method):
            """The host's reply to each of the viewer's `method` requests so far, in order."""
            pending, found = {}, []
            for link, kind, payload in wire.records():
                if kind == "request":
                    pending[link, payload["id"]] = payload["method"]
                elif kind == "reply" and pending.pop((link, payload["id"])) == method:
                    found.append(payload)
            return found

        def connections():
            return sum(kind == "connect" for _, kind, _ in wire.records())

        def linked(link):
            """Once the viewer's connection `link` has subscribed and listed the host's boards."""
            until(f"connection {link}", proc, lambda: require(
                sorted(payload["method"] for at, payload in requests() if at == link) ==
                ["board.list", "events.subscribe"], f"connection {link} sent {requests()}"))

        def quiet(label, count):
            time.sleep(0.55)
            require(len(requests()) == count, f"{label}: unexpected viewer traffic")

        def act(*args):
            nonlocal started
            started = time.monotonic()
            window.xdo(*args)

        def press(*keys):
            act("key", "--delay", 20, *keys)

        def typed(text):
            act("type", "--delay", 25, text)

        def click(point, repeat=1):
            act("mousemove", "--window", window.id, *point, "click", "--repeat", repeat, "--delay", DOUBLE_CLICK_MS, 1)

        def park():
            """Rest the pointer on the canvas's corner, away from anything it lights."""
            window.xdo("mousemove", "--window", window.id, 4, 4)

        def open_by(*args):
            nonlocal lists
            park()
            act(*args)
            lists += 1

        def plus_click():
            park()
            right = max(right for _, _, right in tab_chips(window, window.capture()))
            open_by("mousemove", "--window", window.id, right + 15, window.canvas_height + 16, "click", 1)

        def row_click(state, row, repeat=1):
            top, bottom = state["rows"][row]
            click((state["panel"][0] + 60, (top + bottom) // 2), repeat)
            park()

        def empty(notice=None):
            """The check of a viewer that follows a host with no open board, its notice as in `notice` if given."""
            def check(image):
                replies = answered("board.list")
                require(len(replies) == lists, f"{len(replies)} of {lists} board lists answered")
                require(not listing(replies[-1]["result"]["boards"]), "the host listed an open board")
                require(not requests("board.get"), "the viewer read a board on an empty host")
                require(not scrimmed(window, image), "the switcher is open")
                rgb = image.getpixel((40, 34))
                require(match(rgb, "body"), f"expected the neutral notice of an empty host, got {rgb}")
                heading, detail = bright_pixels(image, (39, 40, 600, 62)), bright_pixels(image, (39, 62, 600, 116))
                require(heading >= 12 and detail >= 12, f"the empty host's notice says nothing: {heading}, {detail}")
                # Muted, where the status says Opening… in ink while the viewer looks for a board.
                bright, muted = status_ink(window, image)
                require(bright == 0 and muted >= 10, f"the status does not say, muted, that no board is open: "
                                                     f"{bright} bright and {muted} muted pixels")
                status_line = image.crop((8, window.canvas_height, window.width - 8, window.canvas_height + 23))
                require(not any(match(rgb, "stale") for rgb in status_line.getdata()), "stale status ink in the footer")
                if notice is not None:
                    require(identical(image.crop(NOTICE), notice.crop(NOTICE)), "the empty host's notice changed")
                return dict(notice_rgb=rgb, heading_ink=heading, detail_ink=detail, status_ink=[bright, muted])
            return check

        def switcher(name, rows=None, focused=None, active=None):
            """Capture until the host has answered every board list asked for and the switcher shows `rows` rows, or
            any number for None, the cursor on row `focused`, and only row `active` saying Active; return what it
            shows."""
            def check(image):
                replies = answered("board.list")
                require(len(replies) == lists, f"{len(replies)} of {lists} board lists answered")
                state = switcher_state(window, image)
                require(state is not None, "the switcher is closed")
                require(rows is None or len(state["rows"]) == rows, f"{len(state['rows'])} rows, expected {rows}")
                require(state["focused"] == focused, f"the cursor is on row {state['focused']}, expected {focused}")
                require(state["active"] == ([] if active is None else [active]),
                        f"rows {state['active']} say Active, expected {active}")
                return state

            frame(window, receipt, name, check, started)
            return receipt["frames"][name]

        def view(name, board, camera):
            """Capture until the window shows the host's latest snapshot of `board`, which the viewer loaded, under
            `camera`, with nothing selected and the switcher closed; return the active tab."""
            snapshot = snapshots[board]
            layout = PerfBoard(snapshot["objects"])

            def probe():
                require(re.search(rf"^board\.get loaded board={board} revision={snapshot['revision']} ",
                                  log.read_text(), re.M),
                        f"the viewer has not loaded revision {snapshot['revision']} of {box.normalize(board)}")
                image = layout.check(window, camera)
                require(not scrimmed(window, image), "the switcher is open")
                require(canvas_outline(image, window.width, window.canvas_height) is None, "an object is selected")
                return image, dict(board=box.normalize(board), revision=snapshot["revision"], camera=camera,
                                   tab=active_tab(window, image), **footer(window, image))

            image, observations = until(name, proc, probe)
            receipt["frames"][name] = dict(first_verified_capture_ms=elapsed(started), **observations)
            image.save(box.out / f"{name}.png")
            return image.crop(observations["tab"])

        # An empty host: a neutral notice, and nothing read but the list of its boards.
        first = frame(window, receipt, "switcher-01-empty-host", empty(), started)
        linked(1)
        quiet("idle on an empty host", 2)
        # R lists them again over a new link, which starts once the last one has ended.
        press("r")
        lists += 1
        frame(window, receipt, "switcher-02-r-on-an-empty-host", empty(first), started)
        linked(2)
        require(connections() == 2, f"R made {connections() - 1} connections, not one")
        open_by("key", "b")
        switcher("switcher-03-b-lists-no-board", rows=0)
        press("Escape")
        frame(window, receipt, "switcher-04-escape-dismisses", empty(first), started)

        # Boards open elsewhere on the host, and one of them closes. The viewer's subscription hears it all, and the
        # viewer reads nothing.
        count = len(requests())
        for name in ("alpha", "beta", "closed", "archived"):
            require(rpc(endpoint, "board.open", root=str(roots[name]))["board"] == boards[name],
                    f"easld did not open {name}")
        require(rpc(endpoint, "board.close", board=boards["closed"])["board"] == boards["closed"],
                "easld did not close a board")
        # The host archives an open board whose root is gone.
        roots["archived"].rmdir()
        hosted = rpc(endpoint, "board.list")["boards"]
        order, row = listing(hosted), {row["board"]: row for row in hosted}
        require(set(order) == {alpha, beta} and row[boards["closed"]]["open"] is False and
                row[boards["archived"]]["open"] is True and row[boards["archived"]]["archived"] is True,
                f"unexpected host listing: {box.normalize(json.dumps(hosted))}")
        discovered = order[0]
        ahead = [row["board"] for row in hosted[:[row["board"] for row in hosted].index(discovered)]]
        require({boards["closed"], boards["archived"]} <= set(ahead), "the closed and archived boards are not listed first")
        until("the host's events", proc, lambda: require(
            {("board.opened", alpha), ("board.opened", beta), ("board.closed", boards["closed"])} <=
            {(payload["event"], payload["board"]) for _, kind, payload in wire.records() if kind == "event"},
            "the viewer's subscription has not heard the boards open"))
        quiet("boards opening on the host", count)
        frame(window, receipt, "switcher-05-boards-open-elsewhere", empty(first), started)
        for board in (alpha, beta):
            snapshots[board] = rpc(endpoint, "board.get", board=board)

        # Another viewer, started without --board now, opens the first board that the host lists as open, local and
        # not archived, past the closed and archived ones listed before it.
        found = LiveWire(box.scratch / "discover.sock", endpoint).start(box, stack)
        discovery = receipt["viewers"]["switcher-discover"] = {"expected_failures": 0}
        # The one app of a config directory takes a second launch.
        apart = box.scratch / "discover-config"
        config_dir(apart)
        started = time.monotonic()
        with box.child("switcher-discover", viewer, "--socket", found.path,
                       env=dict(viewer_env, EASL_DESKTOP_CONFIG_DIR=str(apart))) as (other, other_log):
            other_window = Window(box, display, other)
            layout = PerfBoard(snapshots[discovered]["objects"])

            def opened():
                require(f"board.get loaded board={discovered} revision={REVISION} " in other_log.read_text(),
                        "the viewer has not loaded the first open board")
                return layout.check(other_window, layout.opens(other_window))

            until("switcher-06-discovered", other, opened).save(box.out / "switcher-06-discovered.png")
            receipt["frames"]["switcher-06-discovered"] = dict(first_verified_capture_ms=elapsed(started),
                                                               board=box.normalize(discovered))
            other_window.quit()
            loads, failures = status(other_log, discovery)
            require(len(loads) == 1 and not failures, f"unexpected diagnostics of discovery: {loads + failures}")
        asked = [payload for _, kind, payload in found.records() if kind == "request"]
        require(sorted(payload["method"] for payload in asked) == sorted(SWITCHER_READS) and
                sum(kind == "connect" for _, kind, _ in found.records()) == 1,
                f"discovery sent {[payload['method'] for payload in asked]}")
        switcher_reads(asked, {discovered})
        window.xdo("windowfocus", "--sync", window.id)

        # The switcher lists alpha and beta in the host's order, and filters them by title or ID; it lists no closed or
        # archived board. With no board shown, none says Active.
        a, b = order.index(alpha), order.index(beta)
        open_by("key", "b")
        switcher("switcher-07-b-lists-the-open-boards", rows=2, focused=0)

        def filtered(name, text, rows):
            typed(text)
            switcher(name, rows=rows, focused=0 if rows else None)
            press(*["BackSpace"] * len(text))
            switcher(f"{name}-cleared", rows=2, focused=0)

        filtered("switcher-08-closed-not-listed", roots["closed"].name, 0)
        filtered("switcher-09-archived-not-listed", roots["archived"].name, 0)
        filtered("switcher-10-filter-by-title", "beta", 1)
        names = [*boards.values(), *(root.name for root in roots.values())]
        typed(next(alpha[i:i + 8] for i in range(4, len(alpha) - 7)
                   if not any(alpha[i:i + 8] in name for name in names if name != alpha)))
        switcher("switcher-11-filter-by-id", rows=1, focused=0)
        press("Return")
        layout_a = PerfBoard(snapshots[alpha]["objects"])
        a_fit = layout_a.opens(window)
        pill_alpha = view("switcher-12-enter-opens-alpha-fitted", alpha, a_fit)

        # On alpha: a camera of its own, and the keys and clicks that switch nothing.
        press("4", "Right")
        a_camera = layout_a.after(window, layout_a.after(window, a_fit, "4"), (-64, 0))
        view("switcher-13-alpha-at-100-panned", alpha, a_camera)
        open_by("key", "ctrl+shift+o")
        switcher("switcher-14-ctrl-k-starts-on-alpha", rows=2, focused=a, active=a)
        for step, (key, row) in enumerate((("j", b), ("k", a), ("ctrl+n", b), ("Up", a), ("Down", b), ("ctrl+p", a))):
            press(key)
            switcher(f"switcher-15{'abcdef'[step]}-{key.replace('+', '-')}", rows=2, focused=row, active=a)
        reads = len(requests("board.get"))
        press("Return")
        view("switcher-16-enter-on-alpha-stays", alpha, a_camera)
        open_by("key", "b")
        switcher("switcher-17-b-starts-on-alpha", rows=2, focused=a, active=a)
        # Keys go to the filter, where a 1 would zoom and a q quit.
        typed("1qz")
        switcher("switcher-18-nothing-matches", rows=0)
        press("Return")
        time.sleep(SETTLE_S)
        switcher("switcher-19-enter-without-a-row-stays", rows=0)
        press("Escape")
        view("switcher-20-escape-keeps-the-camera", alpha, a_camera)
        open_by("key", "b")
        state = switcher("switcher-21-b-starts-on-alpha", rows=2, focused=a, active=a)
        # Outside the panel, on alpha's note, which a press that reached the canvas would select.
        note = (round(210 * a_camera[0] + a_camera[1]), round(130 * a_camera[0] + a_camera[2]))
        require(note[0] < state["panel"][0], f"alpha's note at {note} is under the panel")
        click(note)
        park()
        view("switcher-22-click-outside-dismisses", alpha, a_camera)
        require(len(requests("board.get")) == reads, "the switcher read a board without switching")

        # + opens the picker; the second press of a double click must not select a canvas object.
        plus_click()
        row_click(switcher("switcher-23-plus-opens-it", rows=2, focused=a, active=a), b, repeat=2)
        layout_b = PerfBoard(snapshots[beta]["objects"])
        b_fit = layout_b.opens(window)
        pill_beta = view("switcher-24-double-click-opens-beta-fitted", beta, b_fit)
        require(not identical(pill_alpha, pill_beta), "the pill shows the same board on alpha and beta")
        press("2")
        b_camera = layout_b.after(window, b_fit, "2")
        view("switcher-25-beta-at-25", beta, b_camera)

        # An edit on beta, which the viewer shows, reaches it under beta's camera. One on alpha reaches the viewer's
        # subscription too, and the viewer reads nothing for it.
        made = rpc(endpoint, "object.create", board=beta, type="note", frame=dict(x=-300, y=0, w=200, h=300),
                   props={"title": "Live", "markdown": "Made while beta shows"})["object"]
        box.identities[made["id"]] = "<beta-live-note>"
        snapshots[beta] = rpc(endpoint, "board.get", board=beta)
        started = time.monotonic()
        view("switcher-26-an-edit-on-beta-shows", beta, b_camera)
        count = len(requests())
        made = rpc(endpoint, "object.create", board=alpha, type="note", frame=dict(x=0, y=300, w=420, h=100),
                   props={"title": "Away", "markdown": "Made while beta shows"})["object"]
        box.identities[made["id"]] = "<alpha-away-note>"
        snapshots[alpha] = rpc(endpoint, "board.get", board=alpha)
        until("alpha's edit on the viewer's subscription", proc, lambda: require(any(
            kind == "event" and payload["board"] == alpha and payload["event"] == "object.created"
            for _, kind, payload in wire.records()), "not yet"))
        quiet("an edit on alpha while beta shows", count)
        view("switcher-27-an-edit-on-alpha-does-not", beta, b_camera)

        # Back to alpha by keys, at its camera and its latest revision; back to beta by clicks, at beta's camera.
        open_by("key", "b")
        switcher("switcher-28-b-starts-on-beta", rows=2, focused=b, active=b)
        press("j")
        switcher("switcher-29-j", rows=2, focused=a, active=b)
        press("Return")
        require(identical(view("switcher-30-alpha-keeps-its-camera", alpha, a_camera), pill_alpha),
                "alpha's pill changed")
        plus_click()
        row_click(switcher("switcher-31-plus-on-alpha", rows=2, focused=a, active=a), b)
        require(identical(view("switcher-32-beta-keeps-its-camera", beta, b_camera), pill_beta), "beta's pill changed")

        # More boards open, and the list scrolls: whichever row Down moves the cursor to is in view.
        count = len(requests())
        for name in fillers:
            require(rpc(endpoint, "board.open", root=str(roots[name]))["board"] == boards[name],
                    f"easld did not open {name}")
        order = listing(rpc(endpoint, "board.list")["boards"])
        require(len(order) == 2 + len(fillers), f"the host lists {len(order)} open boards")
        catalogued = catalog()
        quiet("boards opening on the host", count)
        open_by("key", "b")
        previous = None
        for step in range(len(order) + 1):
            def scrolled(image):
                replies = answered("board.list")
                require(len(replies) == lists and listing(replies[-1]["result"]["boards"]) == order,
                        f"{len(replies)} of {lists} board lists answered, the last without every open board")
                state = switcher_state(window, image)
                require(state is not None, "the switcher is closed")
                rows, focused = state["rows"], state["focused"]
                heights = [bottom - top for top, bottom in rows]
                require(len(rows) < len(order), f"all {len(order)} rows show: the list does not scroll")
                require(focused is not None and heights[focused] >= max(heights) - 1, "the cursor's row is out of view")
                if step in (0, len(order)):
                    require(state["active"] == [focused], f"the cursor is not on beta, which says Active: {state}")
                if previous is not None:
                    require(not identical(image.crop(state["panel"]), previous.crop(state["panel"])),
                            "Down did not move the cursor")
                return state

            previous = frame(window, receipt, f"switcher-33-scroll-{step:02d}", scrolled, started)
            if step < len(order):
                press("Down")
        press("Escape")
        view("switcher-34-a-long-list-dismissed", beta, b_camera)

        # The ask obj_ship is at one revision on both boards. Its draft keeps B and Ctrl+Shift+O, and its note types
        # the B, but + still opens the picker. Beta must not inherit alpha's draft.
        def sent():
            return [payload for _, payload in requests()]

        open_by("key", "b")
        typed("alpha")
        switcher("switcher-35-filter-alpha", rows=1, focused=0)
        press("Return")
        view("switcher-36-alpha-again", alpha, a_camera)
        composer = Answering(receipt, "switcher-37-alpha-draft", window, proc, endpoint, alpha, sent)
        composer.keys("h")
        composer.look("01-drawer", 1, typing=False, written=False)
        composer.keys("a")
        composer.look("02-a-picks-the-recommended", 1, picked=0, typing=False, written=False)
        draft_keys = receipt["switcher_draft_keys"] = {}

        def draft_key(name, key, *, typing, written):
            before = ui_cpu_ms(proc.pid)
            composer.keys(key)
            time.sleep(SETTLE_S)
            composer.look(name, 1, picked=0, typing=typing, written=written)
            ms = draft_keys[name] = round(ui_cpu_ms(proc.pid) - before, 3)
            require(ms < 50, f"{name}: window thread took {ms} ms")
            require(len(requests("board.list")) == lists, f"{name}: a key that the draft keeps opened the switcher")

        def draft_idle(name, baseline):
            sample = draft_keys[name] = idle(proc.pid)
            require(sample["cpu_ms"] <= 2 * baseline["cpu_ms"] + IDLE_SLACK_MS
                    and sample["slices"] <= 2 * baseline["slices"] + IDLE_SLACK_SLICES,
                    f"{name}: idle was {sample}, before the keys it was {baseline}")

        baseline = draft_keys["picked_idle_before"] = idle(proc.pid)
        draft_key("03a-b-stays-with-the-pick", "b", typing=False, written=False)
        draft_key("03b-open-board-chord-stays-with-the-pick", "ctrl+shift+o", typing=False, written=False)
        draft_idle("picked_idle_after", baseline)
        composer.keys("Tab")
        composer.look("04a-focus-the-empty-note", 1, picked=0, typing=True, written=False)
        baseline = draft_keys["typing_idle_before"] = idle(proc.pid)
        draft_key("04b-the-note-types-b", "b", typing=True, written=True)
        draft_key("04c-open-board-chord-stays-with-the-note", "ctrl+shift+o", typing=True, written=True)
        draft_idle("typing_idle_after", baseline)
        plus_click()
        typed("beta")
        switcher("switcher-38-plus-opens-it-from-the-draft", rows=1, focused=0)
        press("Return")
        view("switcher-39-beta-again", beta, b_camera)
        clean = Answering(receipt, "switcher-40-beta-same-ask", window, proc, endpoint, beta, sent)
        clean.keys("h")
        clean.look("01-drawer", 1, typing=False, written=False)
        clean.look("02-no-draft-from-alpha", 1, picked=-1, typing=False, written=False)
        clean.keys("Return")
        clean.settled(0)
        press("Escape", "Escape", "Home")
        b_refitted = PerfBoard(snapshots[beta]["objects"]).fit(window)
        # As the review found it: `beta`, Ctrl+A, a paste of `alpha` while `xclip` is stopped, and Return, which chose
        # beta before the paste matched anew. What the paste replaces goes at once, so the empty filter lists every
        # board while it waits. Return waits for the paste, the switcher still open, then switches to alpha, which the
        # filter matches once the paste lands.
        filter_paste = SimpleNamespace(box=box, name="switcher", stack=stack, env=viewer_env)
        owner, resume = clipboard_owner(filter_paste, "alpha", "filter-paste-return")
        os.kill(owner.pid, signal.SIGSTOP)
        open_by("key", "b")
        typed("beta")
        switcher("switcher-41-filter-beta", rows=1, focused=0, active=0)
        beta_row = order.index(beta)
        press("ctrl+a", "ctrl+v", "Return")
        time.sleep(SETTLE_S)
        def open_while_the_paste_waits(image):
            state = switcher_state(window, image)
            require(state is not None, "the switcher is closed")
            require(len(state["rows"]) > 1, f"{len(state['rows'])} rows: the filter still holds what the paste replaces")
            require_paste_reader(proc.pid, 0)
            active = [beta_row] if beta_row < len(state["rows"]) else []
            require(state["focused"] == 0 and state["active"] == active,
                    f"the cursor is on row {state['focused']}, and rows {state['active']} say Active, expected {active}")
            return state

        frame(window, receipt, "switcher-41b-return-waits-for-the-paste", open_while_the_paste_waits, started)
        resume()
        owns(filter_paste, owner, "alpha")
        view("switcher-42-alpha-last", alpha, a_camera)
        restored = Answering(receipt, "switcher-43-alpha-draft-restored", window, proc, endpoint, alpha, sent)
        restored.keys("h")
        restored.offsets = composer.offsets
        restored.look("01-the-draft-returned-with-alpha", 1, typing=False, written=True, picked=0, review=True)
        restored.settled(0)
        # As the review found it: the switcher opened while the host had not yet answered its board.list, a paste of
        # `beta` that lands before the list does, and Return, which the switcher took while it listed no rows, so that
        # the viewer never read beta. Return waits for the list, then switches to beta, which the pasted filter
        # matches, with one board.get of beta.
        press("Escape", "Escape")
        reads = len(requests("board.get"))
        owner, resume = clipboard_owner(filter_paste, "beta", "filter-paste-loading")
        os.kill(owner.pid, signal.SIGSTOP)
        wire.gate_next_reply("board.list")
        open_by("key", "b")
        until("the switcher's board.list held at the wire", proc, lambda: require(
            any(kind == "held" for _, kind, _ in wire.records()), "not yet"))
        press("ctrl+v", "Return")
        until("the switcher's clipboard read is waiting", proc,
              lambda: require(paste_readers(proc.pid) == 1, "not yet"))
        resume()
        owns(filter_paste, owner, "beta")
        until("the switcher's clipboard read completed before board.list", proc,
              lambda: require(paste_readers(proc.pid) == 0, "not yet"))
        time.sleep(SETTLE_S)
        require(len(requests("board.get")) == reads and scrimmed(window, window.capture()),
                "return closed the switcher, or switched, before its board.list was answered")
        wire.release()
        view("switcher-44-return-waits-for-the-list-then-beta", beta, b_refitted)
        time.sleep(SETTLE_S)
        loaded = [payload["params"]["board"] for _, payload in requests("board.get")][reads:]
        require(loaded == [beta], f"return after the list came read {box.normalize(json.dumps(loaded))}, not beta once")
        window.quit()

        # One link before R and one after it, which every switch shared, and nothing sent but the three reads.
        records, asked = wire.records(), requests()
        switcher_reads([payload for _, payload in asked], {alpha, beta})
        require(connections() == 2, f"the viewer made {connections()} connections, not 2")
        by_link = {link: [payload["method"] for at, payload in asked if at == link] for link in (1, 2)}
        require(sorted(by_link[1]) == ["board.list", "events.subscribe"] and by_link[2].count("events.subscribe") == 1
                and by_link[2].count("board.list") == lists - 1 == len(answered("board.list")) - 1,
                f"unexpected requests by connection: {by_link}")
        gets = [payload["params"]["board"] for _, payload in requests("board.get")]
        shown = [board for board, _ in groupby(gets)]
        require(shown == [alpha, beta] * 4 and len(gets) == len(shown) + 1,
                f"the viewer read {box.normalize(json.dumps(gets))}, not once for each switch and once for beta's edit")
        heard = [(link, payload["event"], payload["board"]) for link, kind, payload in records if kind == "event"]
        require(heard == [(2, event, board) for event, board in (
            ("board.opened", alpha), ("board.opened", beta), ("board.opened", boards["closed"]),
            ("board.opened", boards["archived"]), ("board.closed", boards["closed"]), ("object.created", beta),
            ("object.created", alpha), *(("board.opened", boards[name]) for name in fillers))],
                f"the viewer's subscription heard {box.normalize(json.dumps(heard))}")
        loads, failures = status(log, stats)
        require([re.search(r" board=(\S+) ", line)[1] for line in loads] == gets and not failures,
                f"unexpected viewer diagnostics: {loads + failures}")
        # The viewer changed no board, nor which are open: both asks are open, unanswered.
        for board in (alpha, beta):
            require(rpc(endpoint, "board.get", board=board) == snapshots[board],
                    f"the viewer changed {box.normalize(board)}")
            ship = object_on(endpoint, board, "obj_ship")["props"]
            require(ship["status"] == "open" and "answer" not in ship,
                    f"the viewer changed {box.normalize(board)}'s ask: {ship}")
        require(catalog() == catalogued, "the viewer opened, closed or changed a board")
        rpc(endpoint, "board.get", board=boards["closed"], error="not_found")
        require(not any((box.home / "zmx").glob("*")), "the switcher journey created terminal session files")
        receipt["switcher"] = json.loads(box.normalize(json.dumps(dict(
            discovered=discovered, listed=order, requests_by_connection=by_link, board_gets=gets, boards_shown=shown,
            host_events=heard, board_lists=lists, connections=connections(), asks_unanswered=True,
            boards_unchanged=True))))

# The find-and-inspect journey's board. A group holds a note with more lines than its tile shows, in few enough
# characters that the host lists all of them, a terminal, and an ask from it; another note lies far from all three.
FIND_NOTE = "# Deploy\n" + "\n".join(f"step {n:02d}" for n in range(1, 49))
FIND_CARDS = [
    card("obj_train", "group", (40, 40, 680, 440), 1, 1, title="Release train",
         members=["obj_checklist", "obj_builder", "obj_ship"]),
    card("obj_checklist", "note", (64, 88, 300, 360), 2, 1, title="Deploy checklist", markdown=FIND_NOTE),
    card("obj_builder", "terminal", (388, 88, 300, 160), 3, 1, title="Builder",
         command=["cargo", "build", "--release"], cwd="/work/app", agent={"model": "opus-ink"}),
    ask("obj_ship", (388, 272, 300, 176), "Ship the release train?",
        [("now", "Ship now", "Checks are green"), ("later", "Later", None)], "now",
        asker={"name": "Builder", "tile": "obj_builder"}),
    card("obj_far", "note", (4000, 3000, 300, 200), 5, 1, title="Faraway notes", markdown="zebra crossing ahead"),
]
# Another window, a viewer of a saved reply, which takes the keyboard from the viewer while a key is held down there.
OTHER_BOARD = "brd_07e40000000000000000"
OTHER_CARDS = [card("obj_other", "note", (40, 40, 300, 160), 1, 1, title="Another window", markdown="It takes keys.")]
# The inspector as src/inspector.rs draws it: a panel INSPECTOR_WIDTH wide, or the window's width less its 12 px margins
# if that is less, centered, with its top edge INSPECTOR_TOP below the window's, over the scrim of the switcher and of
# Find, which draws its panel as the switcher does.
INSPECTOR_TOP = 40
INSPECTOR_WIDTH = 640
# All that the viewer may send while it finds, inspects, copies, and switches boards.
FIND_READS = {"events.subscribe", "board.list", "board.get"}
# What the window's thread may take, in CPU ms, to open Find on the 600-object board, and for Find to take each key
# there, each with the frame it draws, the board under the scrim included: inside the 50 ms that would be a stall.
FIND_UI_MS = 50
FIND_QUERY = "glyph"
# A saved reply with what a tile cuts and the inspector must not, as the reviews of the inspector found it: a URL longer
# than a tile's 160-character line, which only its end tells apart; a title far too long for the heading's two lines;
# a note of 21.8 MB; a shape's text and an arrow's caption that a tile trims, which Copy takes as written, and text of
# nothing but spaces and line ends, which the sheet shows as none and Copy takes as written too; an ask whose option's
# case is a log of 3,000 lines; one whose case passes what Copy takes; a group of 3,000 members; a note of 32 KiB whose
# plain text is 54,599 bytes, as code fenced one column in shows each line's tab as three spaces; and an ask whose
# asker's name is 256 KiB. The sheet reads the first 32 KiB of all it shows, and lays out as much of it at most once
# it is plain text, and Copy takes the first COPY_BYTES of all it copies, as src/inspector.rs has them: GPUI's X11
# clipboard hands text over in one request, and a larger one never arrives.
SAVED_BOARD = "brd_5a7ed000000000000000"
SAVED_URL = "https://example.test/docs/" + "/".join(f"section-{n:02d}" for n in range(1, 20)) + "?variant=blue"
SAVED_TITLE = "Long heading word " * 360
SAVED_HEADING_NOTE = "Under the long heading"
SAVED_NOTE = f"{'A line of the saved reply.':<49}\n" * 436_000
COPY_BYTES = 4 * 1024 * 1024
# Indented, with a blank line, CRLF line ends, and a line end last.
WRITTEN = "  Indented first line, as written\r\n\r\n    a deeper second line, a space after it \r\nthe third line\n"
LOG_WHY = "".join(f"[{n:04d}] compiled crate-{n:04d} ".ljust(84, ".") + "\n" for n in range(2999)) + \
    "[2999] compiled crate-2999 ".ljust(95, ".")
LOG_COPY = f"Ship with the build log?\n\n1. Ship it   ·   Recommended\n    {LOG_WHY}\n2. Hold"
# After an odd number of bytes, two-byte characters past COPY_BYTES: Copy ends on the last character that fits.
VAST_WHY = "é" * (COPY_BYTES // 2 + 1000)
VAST_COPY = f"Ship the vast log?\n\n1. Ship it!   ·   Recommended\n    {VAST_WHY}"
CROWD = [f"obj_gone_{n:04d}" for n in range(3000)]
BLANK = "  \r\n\r\n\t\n"
TABBED_NOTE = " ```\n" + "\tX\n" * 10_920 + "```"
VAST_ASKER = "Asker " + "n" * (256 * 1024 - 6)
NAMED_COPY = "Who asks at such length?\n\n1. Go"
# As the review of the inspector found it: a title of 48 bytes, which the heading's two lines hold in a window 960 px
# wide but not in one NARROW_WIDTH px wide, where it shows above the text, over a note of 32 KiB whose last line is 64
# Ms. The sheet counts the title toward the 32 KiB it shows where it shows it, so that the narrow window drops the Ms.
NARROW_TITLE = "Forty-eight bytes of title, too long when narrow"
NARROW_NOTE = "x\n" * ((32 * 1024 - 64) // 2) + "M" * 64
NARROW_WIDTH = 360
# As the review of text fields found it: in a window QUERY_WIDTH px wide, an X typed into Find after 46 Ws, which ran
# past the end of its field, changed no pixel.
QUERY_WIDTH = 320
# As the review of Find found it: Amberlane and Cobaltlane both list Mooring, which Find matched by the first group that
# listed it only. It matches by each group's title, and by both at once.
LANE_CARDS = [
    card("obj_amberlane", "group", (40, 660, 700, 360), 11, 1, title="Amberlane", members=["obj_mooring"]),
    card("obj_cobaltlane", "group", (80, 700, 700, 360), 12, 1, title="Cobaltlane", members=["obj_mooring"]),
    card("obj_mooring", "note", (120, 760, 300, 160), 13, 1, title="Mooring", markdown="Berth four"),
]
LANE_QUERIES = ("amberlane mooring", "cobaltlane mooring", "amberlane cobaltlane")
# As the review of the inspector found it: an ask of 32,768 bytes, its question, its recommended option and the case for
# it, under which the sheet showed the ask's state, 38 bytes more, and did not say that it showed only the start. The
# sheet counts the state toward the 32 KiB it shows, says that it shows only the start at any width, and Copy takes all
# of it.
TIMETABLE_QUESTION = "Review the timetable?"
TIMETABLE_HEAD = f"{TIMETABLE_QUESTION}\n\n1. Saffron   ·   Recommended\n    "
TIMETABLE_WHY = ("Use the main route. " * 2000)[:32 * 1024 - len(TIMETABLE_HEAD.encode())]
TIMETABLE_COPY = TIMETABLE_HEAD + TIMETABLE_WHY
TIMETABLE_WIDTHS = (NARROW_WIDTH, 505, 506)
SAVED_CARDS = [
    card("obj_link", "browser", (40, 40, 300, 160), 1, 1, title="Long link", url=SAVED_URL),
    card("obj_heading", "note", (380, 40, 300, 160), 2, 1, title=SAVED_TITLE, markdown=SAVED_HEADING_NOTE),
    card("obj_saved", "note", (40, 240, 640, 360), 3, 1, title="Saved reply", markdown=SAVED_NOTE),
    card("obj_written_shape", "shape", (720, 40, 300, 120), 4, 1, kind="text", text=WRITTEN),
    card("obj_written_arrow", "arrow", (720, 200, 300, 0), 5, 1,
         **{"from": dict(point=[720, 200]), "to": dict(point=[1020, 200])}, label=WRITTEN),
    ask("obj_log_ask", (720, 240, 300, 176), "Ship with the build log?",
        [("ship", "Ship it", LOG_WHY), ("hold", "Hold", None)], "ship"),
    ask("obj_vast_ask", (1060, 240, 300, 176), "Ship the vast log?", [("ship", "Ship it!", VAST_WHY)], "ship"),
    card("obj_crowd", "group", (1060, 440, 300, 160), 6, 1, title="Crowd of gone members", members=CROWD),
    card("obj_tabbed", "note", (1400, 40, 300, 160), 7, 1, title="Tabbed code", markdown=TABBED_NOTE),
    card("obj_blank_shape", "shape", (380, 205, 280, 30), 8, 1, kind="text", text=BLANK),
    card("obj_blank_arrow", "arrow", (1060, 220, 300, 0), 9, 1,
         **{"from": dict(point=[1060, 220]), "to": dict(point=[1360, 220])}, label=BLANK),
    ask("obj_named_ask", (1400, 440, 300, 160), "Who asks at such length?", [("go", "Go", None)],
        asker=dict(name=VAST_ASKER)),
    card("obj_narrow", "note", (1740, 40, 300, 160), 10, 1, title=NARROW_TITLE, markdown=NARROW_NOTE),
    *LANE_CARDS,
    ask("obj_timetable", (1060, 680, 300, 176), TIMETABLE_QUESTION, [("saffron", "Saffron", TIMETABLE_WHY)],
        "saffron", asker=dict(name="Astra")),
]
# What the window's thread may take, in CPU ms, to inspect the 21.8 MB note and to copy it, and to inspect each ask,
# the group, and the tabbed note, each with the frame it draws.
INSPECT_UI_MS = 25
# A group of 599 members whose title is 128 KiB, its last word the one Find matches its members by, as the review of
# Find found it: Find copied the title into each member's entry, and the viewer's resident memory grew by 80 MiB as
# Find opened. It may grow by FIND_RSS_KIB at most, from the board as the viewer draws it once it has taken a key. The
# first key a viewer takes, which GPUI draws twice for as its input turns to the keyboard, grows the viewer's resident
# memory by some 4.5 MiB even when it changes nothing on screen, as Home does: lavapipe pages in a third window-sized
# buffer, 2,476 KiB of shared memory, and some 1.6 MiB of anonymous memory. Home takes that key and draws the board the
# same.
CONVOY_BOARD = "brd_c0ffee00000000000000"
CONVOY_TITLE = "W" * (128 * 1024) + " convoy"
CONVOY_MEMBERS = [f"obj_m{n:03d}" for n in range(599)]
CONVOY_CARDS = [
    card("obj_convoy", "group", (-40, -40, 12_000, 6_000), 0, 1, title=CONVOY_TITLE, members=CONVOY_MEMBERS),
    *(card(id, "note", (n % 30 * 400, n // 30 * 300, 300, 200), n + 1, 1, title=f"member {n}", markdown="")
      for n, id in enumerate(CONVOY_MEMBERS)),
]
FIND_RSS_KIB = 4 * 1024
# As the review of Find found it: 599 cancelled asks that name one terminal, whose name is 128 KiB, by `asker.tile`, and
# no name of their own. Find copied the terminal's name into each ask's entry, and the viewer's resident memory grew by
# 78 MiB as Find opened. It may grow by FIND_RSS_KIB at most here too. Each ask is 10 px taller than the one before it,
# by tens, so that the selection ring's height tells which one Enter selects once Page Down and Page Up have moved the
# cursor FIND_PAGE rows at a time, the rows that Find's list shows whole, as src/find.rs has it: 336 px of 46 px rows.
VOYAGER_BOARD = "brd_5a11ed00000000000000"
VOYAGER_NAME = "W" * (128 * 1024) + " voyager"
VOYAGER_CARDS = [
    card("obj_voyager", "terminal", (0, 0, 360, 240), 0, 1, title=VOYAGER_NAME,
         agent={"kind": "fixture", "model": "fixture/model"}),
    *(card(f"obj_a{n:03d}", "question", (n % 30 * 400, 300 + n // 30 * 300, 300, 150 + n % 10 * 10), n + 1, 1,
           question=f"Ask {n}?", status="cancelled", asker={"tile": "obj_voyager"})
      for n in range(599)),
]
FIND_PAGE = 7
# As the review of the inspector found it: once the host cancelled and archived an ask under the sheet, the sheet lost
# who asked it, and Copy took only its question, though board.get still had its asker, option and reason. The sheet
# keeps them, and only the answer goes.
TICKET_CARDS = [ask("obj_ticket", (40, 40, 320, 200), TIMETABLE_QUESTION, [("saffron", "Saffron", "Use the main route")],
                    "saffron", asker=dict(name="Astra"))]
TICKET_COPY = f"{TIMETABLE_HEAD}Use the main route"
# As the review of Find found it: past a match inside a word, Find looked for the next one only after it, and missed
# the `go go` that overlaps it and starts a word in `2 mango go go`, which must come before `1 tango go`, above it; and
# it read back over every mark before each match, so that U+0301 typed into Find, with a title of `a` and 8,192 of
# them, took 147 to 165 ms of the window thread's CPU.
OVERLAP_BOARD = "brd_60600000000000000000"
OVERLAP_CARDS = [
    card("obj_tango", "note", (0, 0, 300, 200), 1, 1, title="1 tango go", markdown=""),
    card("obj_mango", "note", (0, 300, 320, 180), 2, 1, title="2 mango go go", markdown=""),
    card("obj_marks", "note", (400, 0, 300, 200), 3, 1, title="a" + "\u0301" * 8192, markdown=""),
    card("obj_plain", "note", (400, 300, 300, 200), 4, 1, title="Plain note", markdown="nothing here"),
    card("obj_still", "note", (800, 0, 300, 200), 5, 1, title="Other note", markdown="still nothing"),
]


def sheet_lines(image, state):
    """How many lines of text the open inspector shows above its text box: its heading, what the object is, and any
    notice. A line is a run of rows that hold text, 3 rows or more from the next."""
    left, top, right, _ = state["panel"]
    rows = image.crop((left + 13, top + 2, right - 13, state["text"][1] - 2))
    lines, last = 0, None
    for y in range(rows.height):
        if any(min(rgb) >= 0x50 for rgb in rows.crop((0, y, rows.width, y + 1)).getdata()):
            lines += last is None or y - last > 3
            last = y
    return lines


def typed_ink(image, state):
    """How many pixels of the filter of open Find or the switcher are brighter than its muted placeholder ever is: those
    of typed text."""
    left, _, right, _ = state["panel"]
    top, bottom = state["filter"]
    return sum(min(rgb) >= 0xc0 for rgb in image.crop((left + 14, top + 2, right - 14, bottom - 2)).getdata())


def inked_columns(image, box):
    """How many columns of `box` hold a pixel of text, as bright_pixels counts them."""
    crop = image.crop(box)
    return sum(any(min(crop.getpixel((x, y))) >= 125 for y in range(crop.height)) for x in range(crop.width))


def rss_kib(pid):
    """The process's resident memory, in KiB."""
    return int(re.search(r"^VmRSS:\s+(\d+) kB$", Path(f"/proc/{pid}/status").read_text(), re.M)[1])


def inspector_state(window, image):
    """The open inspector's panel, the box of its text inside its edge, and how many of the panel's pixels are amber
    or tinted; None while it is closed."""
    if not scrimmed(window, image):
        return None
    center, y = window.width // 2, INSPECTOR_TOP + 11

    def edge(x, y, dx, dy):
        """The first point from (x, y) along (dx, dy) that is not the panel's fill."""
        while 0 < x < window.width - 1 and 0 < y < window.height - 1 and match(image.getpixel((x, y)), "floating"):
            x, y = x + dx, y + dy
        return x, y

    if not match(image.getpixel((center, y)), "floating"):
        return None
    left, right, top = edge(center, y, -1, 0)[0], edge(center, y, 1, 0)[0], edge(center, y, 0, -1)[1]
    # Clear of the rounded corner and left of the panel's content.
    bottom = edge(left + 11, y, 0, 1)[1]
    for point in ((left, y), (right, y), (center, top), (left + 11, bottom)):
        require(match(image.getpixel(point), "edge"), f"the inspector's edge at {point} is {image.getpixel(point)}")
    require(abs((left + right + 1) / 2 - window.width / 2) <= 1.5 and
            abs(right + 1 - left - min(INSPECTOR_WIDTH, window.width - 24)) <= 1 and
            abs(top - INSPECTOR_TOP) <= 1 and bottom <= window.height - 12,
            f"the inspector's panel spans {(left, top, right, bottom)}")
    # Down a column 16 px in from the panel's left edge, the text's box is the one run of tile color 24 px or taller:
    # one line of text and its padding at least.
    runs, start = [], None
    for row in range(top + 1, bottom + 1):
        inside = match(image.getpixel((left + 16, row)), "panel")
        if inside and start is None:
            start = row
        elif not inside and start is not None:
            if row - start >= 24:
                runs.append((start, row))
            start = None
    require(len(runs) == 1, f"the inspector shows {len(runs)} text boxes: {runs}")
    panel = (left, top, right + 1, bottom + 1)
    # Its heading, left of how to close it.
    title = bright_pixels(image, (left + 13, top + 12, right - 100, top + 34))
    require(title >= 20, f"the inspector shows no title: {title} bright pixels")
    return dict(panel=list(panel), text=[left + 14, runs[0][0], right - 13, runs[0][1]], title_ink=title,
                amber=sum(match(rgb, "stale") for rgb in image.crop(panel).getdata()), tinted=tinted(image, panel))


def copy_button(window, image):
    """A point inside the open inspector's Copy button, the first in its footer: the run of raised gray up from the
    panel's bottom padding, 6 px in from the button's left edge, clear of its rounded corners and of its label."""
    state = inspector_state(window, image)
    require(state is not None, "the inspector is closed")
    left, bottom = state["panel"][0], state["panel"][3] - 1
    x = left + 13 + 6
    rows = [y for y in range(bottom - 14, bottom - 60, -1) if match(image.getpixel((x, y)), "raised")]
    require(len(rows) >= 12, f"no Copy button over the panel's bottom {bottom} at x={x}: {len(rows)} raised rows")
    return x + 4, (rows[0] + rows[-1]) // 2


def inspector_label_width(window, image):
    """How wide the open inspector's footer label is, in px: on the Copy button's row, the run of columns other than
    the panel's fill that ends at the panel's right padding, its words less than 16 px apart."""
    state = inspector_state(window, image)
    require(state is not None, "the inspector is closed")
    _, y = copy_button(window, image)
    left, right = state["panel"][0] + 3, state["panel"][2] - 3
    inked = [x for x in range(left, right) if any(not match(image.getpixel((x, row)), "floating")
                                                  for row in range(y - 6, y + 7))]
    require(inked, "the inspector's footer is empty")
    start = inked[-1]
    for x in reversed(inked):
        if start - x > 16:
            break
        start = x
    return inked[-1] + 1 - start


def prove_request_limit(box, stack, viewer, saved, receipt):
    """As the review found it: on an X server that takes requests of at most 4,194,300 bytes, as Xvfb does with
    `-maxbigreqsize 1`, a Copy longer than one request carries took the clipboard from its owner, then handed nothing
    over. On such a display, the inspector's Copy of the first COPY_BYTES of the 21.8 MB note from the saved reply leaves
    the clipboard to its owner, which still hands over its text once the 2 s that a write has are past; a long URL then
    copies whole."""
    display, env = software_display(box, stack, name="xvfb-tight", options=("-maxbigreqsize", "1"))
    info = box.run("xdpyinfo", env=display)
    limit = re.search(rb"^maximum request size:\s+(\d+) bytes", info.stdout, re.M)
    require(info.returncode == 0 and limit and int(limit[1]) == 4_194_300,
            f"the tight display takes requests of {limit and int(limit[1])} bytes, not 4,194,300")
    kept = "Kept by the owner"
    source = box.scratch / "tight-owner.txt"
    source.write_text(kept, encoding="utf-8")
    owner, _ = stack.enter_context(box.child("tight-owner", "xclip", "-quiet", "-selection", "clipboard", source,
                                            env=display))

    def clipboard():
        try:
            return box.run("xclip", "-o", "-selection", "clipboard", env=display).stdout
        except subprocess.TimeoutExpired:
            return None

    until("xclip owns the tight display's clipboard", owner, lambda: require(clipboard() == kept.encode(), "not yet"))
    started = time.monotonic()
    proc, log = stack.enter_context(box.child("tight-viewer", viewer, "--reply", saved, "--board", SAVED_BOARD,
                                              env=env))
    window = Window(box, display, proc)

    def shown(name, check):
        frame(window, receipt, name, check, started)

    def board(image):
        require(not scrimmed(window, image), "a dialog is open")
        headers = sum(match(rgb, "header") for rgb in image.crop((0, 0, window.width, window.canvas_height))
                      .reduce(4).getdata())
        require(headers >= 200, f"the saved board shows {headers} sampled header pixels")
        return dict(header_samples=headers)

    def found(image):
        state = switcher_state(window, image)
        require(state is not None and len(state["rows"]) == 1, "Find does not show one row")
        return dict(rows=state["rows"])

    def inspecting(image):
        state = inspector_state(window, image)
        require(state is not None, "the inspector is closed")
        return dict(panel=state["panel"])

    def inspect(query, name):
        window.xdo("key", "slash")
        window.xdo("type", "--delay", 25, query)
        shown(f"tight-{name}-found", found)
        window.xdo("key", "Return")
        shown(f"tight-{name}-selected", board)
        window.xdo("key", "i")
        shown(f"tight-{name}-inspected", inspecting)
        window.xdo("key", "c")

    shown("tight-00-saved-reply", board)
    inspect("saved reply", "01-note")
    copied = time.monotonic()
    time.sleep(2.5)
    held = clipboard()
    require(owner.poll() is None and held == kept.encode(),
            f"a Copy past what a request carries took the clipboard: it holds {held[:64] if held else held!r}")
    window.xdo("key", "Escape")
    inspect("long link", "02-link")
    until("the whole URL on the tight display's clipboard", proc,
          lambda: require(clipboard() == SAVED_URL.encode(), "not yet"))
    window.quit()
    receipt["request_limit"] = dict(max_request_bytes=int(limit[1]), copy_bytes=COPY_BYTES,
                                    owner_kept_s=round(time.monotonic() - copied, 1), url_chars=len(SAVED_URL))


def prove_find_inspect(box, viewer, easld, receipt, save):
    """Find and the inspector on a private easld: `/` and Ctrl+F open Find over the board, typing narrows its rows, ↑/↓,
    Tab and Ctrl+N move its cursor, and Enter, held down past X11's repeat, jumps to and selects one object only once
    and opens nothing more. A held `/`, `i` or `b` opens Find, the inspector or the switcher once, and its repeats
    neither type into it nor close it; let go while another window has the keyboard, the key acts again at its next
    press once the viewer has the keyboard back, also when that press waits in the viewer's queue right behind the
    keyboard's return. Keys let go while the viewer's thread is stopped come up all the same: `f` just before Ctrl, `/`
    5 ms before it goes down again, and Space just before `x`, and so do `f`, `/`, `b` and Space when the keyboard
    comes back from another window while the thread is stopped, right before them; Ctrl let go while `f` repeats types
    none of them into Find, and `x` held there repeats. Held as the keyboard leaves and comes back, live or with its
    return queued, `/`, Ctrl+F and `b` open their dialog once and type nothing into it, and Enter jumps once; so does `/`
    held while Shift goes down, or once Caps Lock, Escape when the viewer started, is mapped back and tapped, or Shift
    and the Caps Lock key are tapped under `caps:escape_shifted_capslock`; and Space held over a drag, behind `x` tapped,
    pans the board, live or queued. Enter or `i` then inspects the selection, `i`
    inspects an ask, and the inspector's text scrolls, copies onto the clipboard, follows a host edit, and shows the
    object deleted. An ask that the host resizes to no width under the sheet stays live in it, neutral, and `i` closes
    and opens it again. `A` takes an open ask to the Needs-you drawer, Esc closes each, the link's end closes Find, and
    a board switch from the inspector closes it. On the 600-object board, the window's thread takes at most FIND_UI_MS
    of CPU to open Find and for each key it types. The viewer sends nothing but events.subscribe, board.list and
    board.get. On a board of its own, an ask that the host cancels and archives under the sheet still shows who asked
    it, copies with its option and reason, and `A` does nothing. From a saved reply, a 21.8 MB note opens and copies
    inside INSPECT_UI_MS each, and the clipboard gets its first COPY_BYTES; a long URL copies whole; a title far too
    long for the heading leaves the text and Copy in view; a shape's text and an arrow's caption copy as written, byte
    for byte, and so do a shape's text and an arrow's caption of nothing but spaces and line ends; a 32 KiB note under
    a 48-byte title shows at most 32 KiB in all, its title counted, as the window narrows past where the heading holds
    the title, widens, and narrows again; in a window QUERY_WIDTH px wide, an X typed into Find after 46 Ws, past its
    field's end, shows there with the caret; a note in two groups is found by each group's title and by both; an ask of
    32 KiB says the sheet shows only the start, its state counted, at each width of TIMETABLE_WIDTHS and wide, and
    copies whole; and an ask with a 3,000-line case, an ask with a case past COPY_BYTES, a group of 3,000 members, and
    a 32 KiB note whose plain text is longer each open inside INSPECT_UI_MS, say the sheet shows only the start, and
    copy all of it, or its first COPY_BYTES, cut on a character; an ask whose asker's name is 256 KiB opens inside
    INSPECT_UI_MS, with the start of the name on one line. On a group of 599 members whose title is 128 KiB, Find
    matches every member by that title, and opening it grows the viewer's resident memory by at most FIND_RSS_KIB from
    the board as drawn once Home has taken the viewer's first key; and so on 599 cancelled asks that name one terminal
    whose name is 128 KiB, which Find matches by the name, where Page Down twice and Page Up move its cursor FIND_PAGE
    rows at a time, keeping it in view, and Enter selects the ask on its row. `go go` finds the overlapping match that
    starts a word first, and Find takes each U+0301 typed into it inside FIND_UI_MS, though a title is `a` and 8,192
    of them."""
    endpoint, proxy = box.scratch / "easl.sock", box.scratch / "viewer.sock"
    roots, boards = {}, {}
    for name, cards in (("find", FIND_CARDS), ("perf", perf_cards())):
        roots[name] = box.scratch / name
        roots[name].mkdir()
        boards[name] = seed(box.home, roots[name], cards)
        box.identities[boards[name]] = f"<{name}>"
    find_board, perf_board = boards["find"], boards["perf"]
    with ExitStack() as stack:
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        for name, board in boards.items():
            require(rpc(endpoint, "board.open", root=str(roots[name]))["board"] == board, f"easld did not open {name}")
        perf_snapshot = rpc(endpoint, "board.get", board=perf_board)
        display, viewer_env = software_display(box, stack)

        def options(*names):
            """Replace the keyboard's XKB options with `names`."""
            result = box.run("setxkbmap", "-option", "", *(part for name in names for part in ("-option", name)),
                             env=display)
            require(result.returncode == 0, f"setxkbmap failed: {result.stderr.decode(errors='replace')}")

        # The viewer starts with Caps Lock as Escape, which a step below maps back.
        options("caps:escape")
        wire = LiveWire(proxy, endpoint).start(box, stack)
        stats = receipt["viewers"]["find-inspect"] = {"expected_failures": 1}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("viewer", viewer, "--socket", proxy, "--board", find_board,
                                                  env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid

        def act(*args):
            nonlocal started
            started = time.monotonic()
            window.xdo(*args)

        def shot(name, check):
            """`frame`, and if no capture passes `check` in time, the last one saved for review."""
            try:
                return frame(window, receipt, name, check, started)
            except AssertionError:
                window.capture().save(box.out / f"{name}-failed.png")
                raise

        def press(*keys):
            act("key", "--delay", 20, *keys)

        def typed(text):
            act("type", "--delay", 25, text)

        def requests():
            return [payload for _, kind, payload in wire.records() if kind == "request"]

        def loads(board):
            return len(re.findall(rf"^board\.get loaded board={board} ", log.read_text(), re.M))

        def board_view(name, selected=None, stale=False, offset=(0, 0), tile_pixel=None):
            """Capture until no dialog is open and the canvas shows `selected`: no selection ring for None, one
            centered on the canvas, or `offset` px from its center, for "centered", one (w, h) px and so centered for a
            pair, or any for "any"."""
            def check(image):
                require(not scrimmed(window, image), "a dialog is open")
                if tile_pixel is not None:
                    require(match(image.getpixel(tile_pixel), "body"), "the fitted tile has not painted")
                ring = canvas_outline(image, window.width, window.canvas_height)
                if selected is None:
                    require(ring is None, f"something is selected at {ring}")
                else:
                    require(ring is not None, "nothing is selected")
                    left, top, right, bottom = ring
                    if selected != "any":
                        require(abs((left + right) / 2 - window.width / 2 - offset[0]) <= 2 and
                                abs((top + bottom) / 2 - window.canvas_height / 2 - offset[1]) <= 2,
                                f"the selection ring {ring} is not {offset} px from the canvas's center")
                    if isinstance(selected, tuple):
                        require(abs(right - left - selected[0]) <= 4 and abs(bottom - top - selected[1]) <= 4,
                                f"the selection ring {ring} is not {selected[0]}×{selected[1]}")
                return dict(ring=list(ring) if ring else None, **footer(window, image, stale))
            return shot(name, check)

        def finding(name, rows, focused=0, filtered=None):
            """Capture until Find shows `rows` rows, or any number for None, with the cursor on row `focused`, on a
            neutral panel, and with typed text in its filter if `filtered`, or none if it is False."""
            def check(image):
                state = switcher_state(window, image)
                require(state is not None, "Find is closed")
                require(rows is None or len(state["rows"]) == rows, f"{len(state['rows'])} rows, expected {rows}")
                require(state["focused"] == focused, f"the cursor is on row {state['focused']}, expected {focused}")
                panel = tuple(state["panel"])
                require(tinted(image, panel) == 0, "Find's panel is tinted")
                require(inspector_state(window, image) is None, "the inspector is open under Find")
                ink = typed_ink(image, state)
                require(filtered is None or (ink > 0) == filtered, f"Find's filter has {ink} pixels of typed text")
                return dict(panel=state["panel"], field=state["filter"], rows=state["rows"], focused=state["focused"],
                            typed_ink=ink)
            return shot(name, check)

        def listed(rows, filtered=None):
            """The check of a switcher that lists `rows` boards, with typed text in its filter if `filtered`, or none
            if it is False."""
            def check(image):
                state = switcher_state(window, image)
                require(state is not None and len(state["rows"]) == rows, f"the switcher does not list {rows} boards")
                ink = typed_ink(image, state)
                require(filtered is None or (ink > 0) == filtered, f"the switcher's filter has {ink} pixels of typed text")
                return dict(panel=state["panel"], rows=state["rows"], typed_ink=ink)
            return check

        def inspecting(name, amber=False, same_text=None, other_text=None):
            """Capture until the inspector is open: with an amber notice if `amber`, else neutral, and its text box
            showing as in `same_text`, or otherwise than in `other_text`, if given. Return the text box's pixels."""
            def check(image):
                state = inspector_state(window, image)
                require(state is not None, "the inspector is closed")
                if amber:
                    require(state["amber"] >= 8, f"no amber notice: {state['amber']} amber pixels")
                else:
                    require(state["tinted"] == 0, f"the inspector's panel is tinted: {state['tinted']} pixels")
                text = image.crop(tuple(state["text"]))
                require(bright_pixels(image, tuple(state["text"])) >= 40, "the inspector's text box is empty")
                if same_text is not None:
                    # From its top: a notice above the box moves it down and makes it shorter, and the text that
                    # reaches its padding is cut off where its end now is.
                    w, h = min(text.width, same_text.width), min(text.height, same_text.height) - 10
                    require(identical(text.crop((0, 0, w, h)), same_text.crop((0, 0, w, h))),
                            "the inspector's text moved")
                if other_text is not None:
                    require(not identical(text, other_text), "the inspector's text did not change")
                return dict(state, crop=text)
            image = shot(name, lambda image: {key: value for key, value in check(image).items() if key != "crop"})
            return check(image)["crop"]

        def clipboard_bytes():
            """The clipboard's bytes, as xclip reads them."""
            return box.run("xclip", "-o", "-selection", "clipboard", env=display).stdout

        def clipboard():
            return clipboard_bytes().decode()

        # Fitted: the far note is a speck, and nothing is selected.
        until("the find board's first load", proc, lambda: require(loads(find_board) == 1, "not yet"))
        press("Home")
        zoom, x, y = PerfBoard(FIND_CARDS).fit(window)
        far_pixel = (round(x + 4150 * zoom), round(y + 3100 * zoom))
        fitted = board_view("find-01-fit", tile_pixel=far_pixel)
        # `/` lists every object; typing narrows to the far note, whose text alone holds the word.
        press("slash")
        finding("find-02-slash-lists-every-object", rows=len(FIND_CARDS))
        typed("zebra")
        finding("find-03-zebra", rows=1)
        # Enter held past X11's repeat jumps once: to the far note at 100%, centered and selected, and its repeats
        # neither inspect it nor reach the board.
        act("keydown", "Return", "sleep", HOLD_S, "keyup", "Return")
        board_view("find-04-held-enter-jumps-once", selected=(300, 200))
        time.sleep(SETTLE_S)
        board_view("find-05-and-opens-nothing-more", selected=(300, 200))
        press("ctrl+bracketleft")
        returned = board_view("find-05a-back-to-fitted-board")
        canvas = (0, 0, window.width, window.canvas_height)
        require(identical(fitted.crop(canvas), returned.crop(canvas)), "Back did not restore the fitted canvas")
        width, height, canvas_height = window.width, window.height, window.canvas_height
        act("windowsize", "--sync", window.id, 220, 310)
        window.width, window.height, window.canvas_height = 220, 310, canvas_height + 310 - height
        # The names of the menus are close together in a narrow footer. View is the fourth.
        view = 117
        act("mousemove", "--window", window.id, view, window.height - 10, "click", 1)

        def view_menu_top(image):
            require(match(image.getpixel((20, 8)), "floating"), "the View menu is not fitted vertically")
            require(bright_pixels(image, (20, 8, 120, 28)) >= 15, "Go to is not visible")
            return {}

        shot("find-05b-short-view-menu-keeps-go-to-visible", view_menu_top)
        act("mousemove", "--window", window.id, 50, 18, "click", 1)
        finding("find-05c-short-menu-opens-go-to", rows=None)
        press("Escape")
        board_view("find-05d-close-short-go-to")
        act("mousemove", "--window", window.id, view, window.height - 10, "click", 1)
        shot("find-05e-reopen-short-view-menu", view_menu_top)
        act("mousemove", "--window", window.id, 50, 100, "click", "--repeat", 20, "5")

        def view_menu(image):
            rows = view_menu_rows(window, image)
            # Below it are the four Steps, Clear, Hide Board Chrome on two lines here, and Exit Group.
            require(len(rows) >= 9, "Forward is not visible above the last commands")
            return dict(forward_row=rows[-9])

        shot("find-05f-scroll-short-menu-to-forward", view_menu)
        forward = receipt["frames"]["find-05f-scroll-short-menu-to-forward"]["forward_row"]
        act("mousemove", "--window", window.id, 50, forward, "click", 1)
        act("windowsize", "--sync", window.id, width, height)
        window.width, window.height, window.canvas_height = width, height, canvas_height
        board_view("find-05g-view-menu-forward-selects-the-far-note", selected=(300, 200))
        # Enter, pressed again, inspects the selection; Esc closes the inspector and keeps the selection.
        press("Return")
        inspecting("find-06-enter-inspects-the-far-note")
        press("Escape")
        board_view("find-07-escape-closes-the-inspector", selected=(300, 200))
        # `/` held past X11's repeat opens Find once and types none of its repeats; pressed again, it types itself, which
        # only the terminal's working directory holds.
        act("keydown", "slash", "sleep", HOLD_S, "keyup", "slash")
        finding("find-07a-held-slash-opens-find-once", rows=len(FIND_CARDS))
        time.sleep(SETTLE_S)
        finding("find-07b-and-types-none-of-its-repeats", rows=len(FIND_CARDS))
        press("slash")
        finding("find-07c-slash-again-types-itself", rows=1)
        press("Escape")
        # `i` held inspects the selection once, and its repeats leave the inspector open; pressed again, it closes it.
        act("keydown", "i", "sleep", HOLD_S, "keyup", "i")
        inspecting("find-07d-held-i-inspects-once")
        time.sleep(SETTLE_S)
        inspecting("find-07e-and-its-repeats-leave-it-open")
        press("i")
        board_view("find-07f-i-again-closes-it", selected=(300, 200))

        # Another window takes the keyboard while `/`, `i` or `b` is held down in the viewer, and the key is let go
        # there: X11 gives its release to the other window, so once the viewer has the keyboard back, the key acts at
        # its next press, also when the viewer's thread is stopped while the keyboard comes back and the key goes down
        # again, so that both wait in its queue, as the review found it.
        other_reply = box.scratch / "other.ndjson"
        other_reply.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=dict(
            board=OTHER_BOARD, root="/synthetic", revision=1, objects=OTHER_CARDS))) + "\n", encoding="utf-8")
        other_proc, _ = stack.enter_context(box.child("other-viewer", viewer, "--reply", other_reply,
                                                      "--board", OTHER_BOARD, env=viewer_env))
        other = Window(box, display, other_proc)
        window.xdo("windowraise", window.id, "windowfocus", "--sync", window.id)

        def away(key):
            """Hold `key` down in the viewer, give the keyboard to the other window, and let go of `key` there."""
            act("keydown", key, "sleep", 0.3, "windowfocus", "--sync", other.id, "sleep", 0.3, "keyup", key,
                "sleep", 0.1)

        def back(key, paused=False):
            """Give the keyboard back to the viewer and press `key`. With `paused`, the viewer's thread is stopped while
            the keyboard comes back and `key` goes down, and goes on while `key` is still down."""
            if not paused:
                act("windowfocus", "--sync", window.id, "sleep", 0.1, "key", key)
                return
            os.kill(pid, signal.SIGSTOP)
            try:
                act("windowfocus", "--sync", window.id, "sleep", 0.1, "keydown", key, "sleep", 0.1)
            finally:
                os.kill(pid, signal.SIGCONT)
            act("sleep", 0.2, "keyup", key)

        away("slash")
        back("slash")
        finding("find-07g-slash-let-go-while-away-types-itself-pressed-again", rows=1, filtered=True)
        press("Escape")
        away("slash")
        finding("find-07h-slash-held-before-away-opened-find", rows=len(FIND_CARDS), filtered=False)
        back("slash", paused=True)
        finding("find-07i-and-types-itself-pressed-again-behind-the-keyboards-return", rows=1, filtered=True)
        press("Escape")
        away("i")
        inspecting("find-07j-i-held-before-away-inspects")
        back("i", paused=True)
        board_view("find-07k-and-closes-it-pressed-again-behind-the-keyboards-return", selected=(300, 200))
        away("i")
        back("i")
        board_view("find-07l-i-let-go-while-away-closes-it-pressed-again", selected=(300, 200))

        # As the review found it: of the keys that wait for the viewer's thread, which GPUI reads together, it dropped a
        # release that another release followed, or that the same key's press followed within 20 ms. Let go while the
        # thread is stopped, `f` 40 ms before Ctrl, after Ctrl+F opened Find, left Find taking `f` pressed again for a
        # repeat of it; `/` let go and pressed again 5 ms later did the same; and Space let go just before `x` left the
        # next click dragging the board. Each acts now. Ctrl let go while `f` repeats types none of them into Find, and
        # `x` held in Find repeats into it.
        def paused(*args):
            """Run xdotool with `args` while the viewer's thread is stopped: what they send waits in its queue."""
            os.kill(pid, signal.SIGSTOP)
            try:
                act(*args)
            finally:
                os.kill(pid, signal.SIGCONT)

        def refocused(*args):
            """Give the keyboard to the other window, then, while the viewer's thread is stopped, back to the viewer, and
            run xdotool with `args`: the keyboard's return waits in its queue, and what `args` send right behind it."""
            act("windowfocus", "--sync", other.id, "sleep", 0.2)
            paused("windowfocus", "--sync", window.id, "sleep", 0.1, *args)

        def held_across(key, name, check, way):
            """Hold `key` down, give the keyboard to the other window and back while it repeats, with the viewer's thread
            stopped while it comes back if `way` is "queued", and let `key` go: `check` the window then as `name`, and
            again SETTLE_S later."""
            act("keydown", key, "sleep", 0.3, "windowfocus", "--sync", other.id, "sleep", 0.3)
            (paused if way == "queued" else act)("windowfocus", "--sync", window.id, "sleep", HOLD_S)
            act("keyup", key)
            check(name)
            time.sleep(SETTLE_S)
            check(f"{name}-settled")

        act("keydown", "ctrl+f")
        finding("find-07m-ctrl-f-held-opens-find", rows=len(FIND_CARDS), filtered=False)
        paused("keyup", "f", "sleep", 0.04, "keyup", "ctrl")
        act("sleep", 0.4, "key", "f")
        finding("find-07n-f-let-go-just-before-ctrl-types-itself-pressed-again", rows=1, filtered=True)
        press("Escape")
        act("keydown", "slash")
        finding("find-07o-slash-held-opens-find", rows=len(FIND_CARDS), filtered=False)
        paused("keyup", "slash", "sleep", 0.005, "keydown", "slash")
        act("sleep", 0.1, "keyup", "slash")
        finding("find-07p-slash-let-go-and-pressed-again-5-ms-later-types-itself", rows=1, filtered=True)
        press("Escape")
        act("keydown", "ctrl+f", "sleep", 0.2, "keyup", "ctrl", "sleep", HOLD_S, "keyup", "f")
        finding("find-07q-ctrl-let-go-while-f-repeats-opens-find", rows=len(FIND_CARDS), filtered=False)
        time.sleep(SETTLE_S)
        finding("find-07r-and-types-none-of-its-repeats", rows=len(FIND_CARDS), filtered=False)
        press("x")
        finding("find-07s-x-types-itself", rows=0, focused=None, filtered=True)
        press("BackSpace")
        act("keydown", "x", "sleep", HOLD_S, "keyup", "x")
        quiet(proc)
        finding("find-07t-x-held-repeats-into-find", rows=0, focused=None, filtered=True)
        once, held = (receipt["frames"][name]["typed_ink"] for name in ("find-07s-x-types-itself",
                                                                          "find-07t-x-held-repeats-into-find"))
        require(held >= 3 * once, f"x held types {held} pixels into Find, and x once {once}")
        press("Escape")
        act("keydown", "space", "keydown", "x")
        paused("keyup", "space", "keyup", "x")
        act("mousemove", "--window", window.id, 20, 20, "click", 1)
        board_view("find-07u-space-let-go-just-before-x-a-click-selects-nothing")
        # As the review found it next: with the keyboard's return in the same queue, which GPUI reads together. `f` let go
        # 40 ms before Ctrl, after Ctrl+F opened Find, left Find taking `f` pressed again for a repeat of it, and `/` let
        # go and pressed again 5 ms later did the same. Each acts now, and Space comes up, let go 20 ms before `g` goes
        # down, or just before `x` or Ctrl comes up, which left the next click dragging the board.
        refocused("keydown", "ctrl+f", "keyup", "f", "sleep", 0.04, "keyup", "ctrl")
        act("sleep", 0.4, "key", "f")
        finding("find-07v-f-let-go-before-ctrl-behind-the-keyboards-return-types-itself-pressed-again", rows=1,
                filtered=True)
        press("Escape")
        refocused("keydown", "slash", "keyup", "slash", "sleep", 0.005, "keydown", "slash")
        act("sleep", 0.1, "keyup", "slash")
        finding("find-07w-slash-let-go-and-pressed-again-behind-the-keyboards-return-types-itself", rows=1,
                filtered=True)
        press("Escape")
        act("mousemove", "--window", window.id, window.width // 2, window.canvas_height // 2, "click", 1)
        board_view("find-07x-a-click-selects-the-far-note", selected=(300, 200))
        refocused("keydown", "space", "keyup", "space", "sleep", 0.02, "key", "g")
        act("mousemove", "--window", window.id, 20, 20, "click", 1)
        board_view("find-07y-space-let-go-before-g-behind-the-keyboards-return-a-click-selects-nothing")
        act("mousemove", "--window", window.id, window.width // 2, window.canvas_height // 2, "click", 1)
        board_view("find-07z-a-click-selects-the-far-note-again", selected=(300, 200))
        refocused("keydown", "space", "keydown", "x", "keyup", "space", "keyup", "x")
        act("mousemove", "--window", window.id, 20, 20, "click", 1)
        board_view("find-07za-space-let-go-before-x-behind-the-keyboards-return-a-click-selects-nothing")
        act("mousemove", "--window", window.id, window.width // 2, window.canvas_height // 2, "click", 1)
        board_view("find-07zb-a-click-selects-the-far-note-once-more", selected=(300, 200))
        refocused("keydown", "space", "keydown", "ctrl", "keyup", "space", "keyup", "ctrl")
        act("mousemove", "--window", window.id, 20, 20, "click", 1)
        board_view("find-07zc-space-let-go-before-ctrl-behind-the-keyboards-return-a-click-selects-nothing")

        # As the review found it next. A key held down as the keyboard leaves and comes back is down still, and X11
        # repeats it into the viewer once back, but the viewer took its first repeat there for a press: `/` and Ctrl+F
        # opened Find, then typed into it, and Enter, which had jumped from Find, inspected what it jumped to. X11 reports
        # the keys down as the keyboard comes back, and each acts once now, live or with the keyboard's return queued
        # behind the viewer's stopped thread; and so does `/` held while Shift goes down, though its repeats are `?`.
        def find_open(name):
            finding(name, rows=len(FIND_CARDS), filtered=False)

        for way in ("live", "queued"):
            held_across("slash", f"find-07zd-slash-held-as-the-keyboard-leaves-and-comes-back-{way}", find_open, way)
            press("Escape")
            held_across("ctrl+f", f"find-07ze-ctrl-f-held-as-the-keyboard-leaves-and-comes-back-{way}", find_open, way)
            press("Escape", "slash")
            typed("zebra")
            finding(f"find-07zf-zebra-{way}", rows=1)
            held_across("Return", f"find-07zg-enter-held-as-the-keyboard-leaves-and-comes-back-jumps-once-{way}",
                        lambda name: board_view(name, selected=(300, 200)), way)
        act("keydown", "slash", "sleep", 0.15, "keydown", "shift", "sleep", HOLD_S, "keyup", "slash", "keyup", "shift")
        find_open("find-07zh-slash-held-with-shift-pressed-before-it-repeats-opens-find-once")
        time.sleep(SETTLE_S)
        find_open("find-07zi-and-types-none-of-its-repeats")
        press("Escape")

        # As the review found it next: the viewer told a modifier, whose press GPUI reports as no key-down event, by the
        # keysym that its key types alone, as the server mapped keys when the viewer started. It started with Caps Lock as
        # Escape, and once Caps Lock was Caps Lock again, a tap of it put the record a press ahead of GPUI's key-down
        # events, as Shift and Caps Lock did with `caps:escape_shifted_capslock`, where Caps Lock alone is Escape: `/`
        # held after either typed its repeats into Find. The record reads the keymap anew when it changes, and tells a
        # modifier as GPUI does, by the keysym at the level that the modifiers down, latched and locked pick.
        options()
        press("Caps_Lock")
        act("keydown", "slash", "sleep", HOLD_S, "keyup", "slash")
        find_open("find-07zj-caps-lock-mapped-anew-and-tapped-then-slash-held-opens-find-once")
        press("Escape", "Caps_Lock")
        options("caps:escape_shifted_capslock")
        # Shift and the Caps Lock key, whose keysym alone is Escape then: Caps Lock.
        act("keydown", "shift", "key", "66", "keyup", "shift")
        act("keydown", "slash", "sleep", HOLD_S, "keyup", "slash")
        find_open("find-07zk-shift-and-the-caps-lock-key-then-slash-held-opens-find-once")
        press("Escape")
        act("keydown", "shift", "key", "66", "keyup", "shift")
        options()

        # As the review found it next: Space held over a drag, behind `x` tapped, came up with `x` when all of it waited
        # behind the viewer's stopped thread, before the click, which then selected instead of panning. The record has
        # the click too now, and a release after it waits for it. Live, then queued, each drag pans the far note by
        # (85, 35) px, there and back.
        x, y = window.width // 2, window.canvas_height // 2
        act("mousemove", "--window", window.id, x, y, "click", 1)
        board_view("find-07zl-a-click-selects-the-far-note", selected=(300, 200))

        def drag(dx, dy):
            """Space down, `x` tapped, a drag by (dx, dy) from the canvas's center, and Space up."""
            return ("mousemove", "--window", window.id, x, y, "keydown", "space", "keydown", "x", "keyup", "x",
                    "mousedown", 1, "mousemove", "--window", window.id, x + dx, y + dy, "mouseup", 1, "keyup", "space")

        act(*drag(85, 35))
        board_view("find-07zm-space-held-over-a-drag-behind-x-pans", selected=(300, 200), offset=(85, 35))
        act("mousemove", "--window", window.id, x, y)
        paused(*drag(-85, -35)[5:])
        board_view("find-07zn-and-so-behind-the-viewers-stopped-thread", selected=(300, 200))

        # Ctrl+F: "release" names the group, which comes first, then its members by reading order.
        press("ctrl+f")
        finding("find-08-ctrl-f", rows=len(FIND_CARDS))
        typed("release")
        finding("find-09-release", rows=4)
        for step, (key, row) in enumerate((("Down", 1), ("Tab", 2), ("shift+Tab", 1), ("Up", 0), ("ctrl+n", 1))):
            press(key)
            finding(f"find-10{'abcde'[step]}-{key.replace('+', '-').lower()}", rows=4, focused=row)
        press("Return")
        board_view("find-11-enter-jumps-to-the-checklist", selected=(300, 360))

        # `i` inspects it: its 49 lines scroll, from the top to the end and back.
        press("i")
        top = inspecting("find-12-i-inspects-the-checklist")
        press("Down", "Down", "Down")
        inspecting("find-13-down-scrolls", other_text=top)
        press("End")
        end = inspecting("find-14-end", other_text=top)
        press("End")
        inspecting("find-15-end-again-stays", same_text=end)
        press("Home")
        inspecting("find-16-home", same_text=top)
        # C copies the note's Markdown whole, through the clipboard that GPUI serves off the window's thread.
        press("c")
        until("the copied note on the clipboard", proc, lambda: require(clipboard() == FIND_NOTE, "not yet"))
        # The host edits the note under the inspector, which follows it, then deletes it, which it shows in amber.
        checklist = object_on(endpoint, find_board, "obj_checklist")
        rpc(endpoint, "object.update", id="obj_checklist", rev=checklist["rev"],
            props={"markdown": FIND_NOTE.replace("# Deploy", "# Deploy today")})
        edited = inspecting("find-17-a-host-edit-shows", other_text=top)
        require(rpc(endpoint, "object.delete", id="obj_checklist") == {}, "easld did not delete the checklist")
        started = time.monotonic()
        inspecting("find-18-deleted-shows-in-amber", amber=True, same_text=edited)
        press("Escape")
        board_view("find-19-escape-with-nothing-selected")

        # Find the ask, then inspect it: the inspector offers its answer, and A takes it to the drawer, where the recommended option is picked and nothing is sent.
        press("slash")
        typed("ship")
        finding("find-20-ship", rows=1)
        press("Return")
        board_view("find-21-enter-jumps-to-the-ask", selected=(300, 176))
        press("i")
        inspecting("find-22-i-inspects-the-ask")
        press("a")

        def drawer_answering(image):
            state = drawer_state(window, image)
            require(state is not None, "the drawer is closed")
            require(state["focused"] == 0, f"the ask is not highlighted: {state}")
            require(any(option["picked"] for option in state["options"]), "A did not pick an option")
            require(not scrimmed(window, image), "a dialog is open")
            return dict(focused=state["focused"])

        shot("find-23-a-answers-in-the-drawer", drawer_answering)
        press("Escape", "Escape")
        board_view("find-24-escape-twice-closes-the-drawer", selected="any")
        require("object.update" not in {request["method"] for request in requests()}, "the viewer sent an answer")

        # As the review found it: the host resizes the inspected ask to no width, which leaves it on the board, open, at
        # a new revision, with nothing to draw. The sheet follows it, neutral, without saying it is deleted, and `i`
        # closes it and, the ask still selected, opens it again as it is. With its width back, it shows selected.
        def sheet_head(image):
            """The open inspector's state, and its lines above its text box: its heading, what the object is, and any
            notice."""
            state = inspector_state(window, image)
            require(state is not None, "the inspector is closed")
            left, top, right, _ = state["panel"]
            return state, image.crop((left + 13, top + 2, right - 13, state["text"][1] - 2))

        def live_ask(name, other_head=None, same_head=None):
            """Capture until the inspector is open and neutral, its lines above its text box showing otherwise than in
            `other_head`, or as in `same_head`, if given. Return those lines' pixels."""
            def check(image):
                state, head = sheet_head(image)
                require(state["amber"] == 0 and state["tinted"] == 0,
                        f"the sheet is not neutral: {state['amber']} amber and {state['tinted']} tinted pixels")
                require(other_head is None or not identical(head, other_head), "the sheet did not follow the ask")
                require(same_head is None or identical(head, same_head), "the sheet shows the ask otherwise")
                return state
            return sheet_head(shot(name, check))[1]

        press("i")
        head = live_ask("find-24a-i-inspects-the-selected-ask")
        ship = object_on(endpoint, find_board, "obj_ship")
        rpc(endpoint, "object.update", id="obj_ship", rev=ship["rev"], frame=dict(w=0))
        flat = object_on(endpoint, find_board, "obj_ship")
        require(flat["rev"] == ship["rev"] + 1 and flat["frame"]["w"] == 0 and flat["props"]["status"] == "open",
                f"easld did not keep the resized ask open on the board: {box.normalize(json.dumps(flat))}")
        started = time.monotonic()
        flat_head = live_ask("find-24b-the-sheet-follows-the-ask-resized-to-no-width", other_head=head)
        press("i")
        board_view("find-24c-i-closes-it")
        press("i")
        live_ask("find-24d-i-opens-it-again", same_head=flat_head)
        press("Escape")
        rpc(endpoint, "object.update", id="obj_ship", rev=flat["rev"], frame=dict(w=ship["frame"]["w"]))
        started = time.monotonic()
        board_view("find-24e-its-width-back-it-shows-selected", selected="any")

        # The link ends with Find open: Find closes, and the view stays, stale, until R.
        press("slash")
        finding("find-25-find-before-the-link-ends", rows=len(FIND_CARDS) - 1)
        started = time.monotonic()
        wire.disconnect()
        board_view("find-26-the-links-end-closes-find", selected="any", stale=True)
        press("r")
        until("the find board after R", proc, lambda: require(loads(find_board) >= 2, "not yet"))
        board_view("find-27-r-reconnects", selected="any")

        # A board switch from the inspector closes it.
        press("slash")
        typed("builder")
        finding("find-28-builder", rows=2)
        press("Return")
        board_view("find-29-the-builder", selected=(300, 160))
        press("i")
        inspecting("find-30-i-inspects-the-builder")
        # `b` held opens the switcher once, and types none of its repeats into its filter.
        act("keydown", "b", "sleep", HOLD_S, "keyup", "b")
        shot("find-31-held-b-opens-the-switcher-over-the-inspector", listed(2))
        time.sleep(SETTLE_S)
        shot("find-31a-and-types-none-of-its-repeats", listed(2, filtered=False))
        # Let go while another window has the keyboard, its next press once back types itself, which every board's ID
        # holds, also behind the keyboard's return while the viewer's thread is stopped.
        press("Escape")
        away("b")
        shot("find-31b-b-held-before-away-opens-the-switcher", listed(2, filtered=False))
        back("b", paused=True)
        shot("find-31c-and-types-itself-pressed-again-behind-the-keyboards-return", listed(2, filtered=True))
        press("BackSpace", "Escape")
        away("b")
        back("b")
        shot("find-31d-b-let-go-while-away-types-itself-pressed-again", listed(2, filtered=True))
        press("BackSpace", "Escape")
        refocused("keydown", "b", "keyup", "b", "sleep", 0.005, "keydown", "b")
        act("sleep", 0.1, "keyup", "b")
        shot("find-31e-b-let-go-and-pressed-again-behind-the-keyboards-return-types-itself", listed(2, filtered=True))
        press("BackSpace")
        shot("find-31f-backspace-empties-the-filter", listed(2, filtered=False))
        # As the review found it next, `b` held as the keyboard leaves and comes back typed its repeats once back into the
        # switcher that it had opened: it opens it once, live or queued.
        for way in ("live", "queued"):
            press("Escape")
            held_across("b", f"find-31g-b-held-as-the-keyboard-leaves-and-comes-back-{way}",
                        lambda name: shot(name, listed(2, filtered=False)), way)
        box.stop(other_proc)
        typed("perf")
        shot("find-32-perf", listed(1))
        press("Return")
        layout = PerfBoard(perf_snapshot["objects"])

        def switched():
            require(loads(perf_board) == 1, "the perf board has not loaded")
            image = layout.check(window, layout.opens(window))
            require(not scrimmed(window, image), "a dialog is open")
            return image

        until("find-33-the-switch-closes-the-inspector", proc, switched).save(
            box.out / "find-33-the-switch-closes-the-inspector.png")
        receipt["frames"]["find-33-the-switch-closes-the-inspector"] = dict(
            first_verified_capture_ms=elapsed(started), camera=layout.opens(window))

        # On the 600-object board, fitted with every tile in view: what the window's thread takes to open Find and
        # for each key typed into it, each until the viewer is idle again.
        quiet(proc)
        before = ui_cpu_ms(pid)
        press("slash")
        quiet(proc)
        opened = round(ui_cpu_ms(pid) - before, 1)
        keys = []
        for key in FIND_QUERY:
            before = ui_cpu_ms(pid)
            press(key)
            quiet(proc)
            keys.append(round(ui_cpu_ms(pid) - before, 1))
        matching = sum(FIND_QUERY in o["props"].get("title", "").lower() for o in perf_snapshot["objects"])
        finding("find-34-glyph-on-600-objects", rows=None)
        require(max([opened, *keys]) <= FIND_UI_MS,
                f"Find took {opened} ms of the window thread's CPU to open and {keys} ms for its keys, over {FIND_UI_MS}")
        press("Return")
        board_view("find-35-enter-jumps-on-600-objects", selected="centered")
        window.quit()

        sent = requests()
        methods = [request["method"] for request in sent]
        subscriptions = [request["params"].get("board") for request in sent if request["method"] == "events.subscribe"]
        unexpected = {request["method"] for request in sent if request["method"] not in FIND_READS and not (
            request["method"] in {"changes.preview", "image.preview"} and request["params"]["board"] == perf_board)}
        require(not unexpected, f"the viewer sent more than reads: {sorted(unexpected)}")
        require(subscriptions.count(None) == 2, f"foreground subscriptions changed: {subscriptions}")
        require({board for board in subscriptions if board is not None} == {find_board},
                f"background attention did not follow the parked board alone: {subscriptions}")
        ship = object_on(endpoint, find_board, "obj_ship")["props"]
        require(ship["status"] == "open" and "answer" not in ship, f"the viewer changed the ask: {ship}")
        require(rpc(endpoint, "board.get", board=perf_board) == perf_snapshot, "the viewer changed the perf board")
        _, failures = status(log, stats)
        require(len(failures) == 1 and failures[0].startswith("board stream failed:"),
                f"unexpected viewer diagnostics: {failures}")

        # As the review found it: once the host cancelled and archived an ask under the sheet, the sheet lost who asked
        # it, and Copy took only its question, though board.get still had its asker, option and reason. On a board of
        # its own, opened now, a viewer straight on easld inspects the open ask: its heading, what it is, where, and who
        # asks it. The host cancels it, then archives it, and the sheet follows each, still neutral and naming who
        # asked it; Copy takes the question, the option and its reason; and `A` neither takes it to Needs you nor
        # closes the sheet, as the ask no longer waits on the user. The viewer changes nothing on the host.
        roots["ticket"] = box.scratch / "ticket"
        roots["ticket"].mkdir()
        ticket_board = boards["ticket"] = seed(box.home, roots["ticket"], TICKET_CARDS)
        box.identities[ticket_board] = "<ticket>"
        require(rpc(endpoint, "board.open", root=str(roots["ticket"]))["board"] == ticket_board,
                "easld did not open the ticket board")
        ticket_stats = receipt["viewers"]["find-inspect-ticket"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("ticket-viewer", viewer, "--socket", endpoint, "--board",
                                                  ticket_board, env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid
        until("the ticket board's first load", proc, lambda: require(loads(ticket_board) == 1, "not yet"))
        board_view("find-80-the-ticket-board")
        press("slash")
        typed("timetable")
        finding("find-81-timetable", rows=1)
        press("Return")
        board_view("find-82-the-ticket", selected="centered")
        press("i")

        def asked_by(name):
            """Capture until the inspector shows, above its neutral text, its heading, what the object is, where, and
            who asks it: four lines."""
            def check(image):
                state = inspector_state(window, image)
                require(state is not None and state["tinted"] == 0, "no neutral inspector")
                above = sheet_lines(image, state)
                require(above == 4, f"the sheet shows {above} lines above its text, not 4")
                return dict(state, lines_above_text=above)
            return shot(name, check)

        asked_by("find-83-i-inspects-the-open-ticket")
        ticket = object_on(endpoint, ticket_board, "obj_ticket")
        for step, (props, state) in enumerate(((dict(status="cancelled"), "cancelled"),
                                               (dict(archived=True), "archived"))):
            started = time.monotonic()
            ticket = rpc(endpoint, "object.update", id="obj_ticket", rev=ticket["rev"], props=props)["object"]
            revision = rpc(endpoint, "board.get", board=ticket_board)["revision"]
            until(f"the viewer loads the {state} ticket", proc, lambda: require(
                f"board.get loaded board={ticket_board} revision={revision} " in log.read_text(), "not yet"))
            asked_by(f"find-8{4 + step}-the-{state}-ticket-names-who-asked-it")
        require(ticket["props"]["status"] == "cancelled" and ticket["props"]["archived"] is True,
                f"easld did not cancel and archive the ticket: {ticket['props']}")
        press("c")
        until("the closed ticket on the clipboard", proc, lambda: require(clipboard() == TICKET_COPY, "not yet"))
        press("a")
        quiet(proc)
        asked_by("find-86-a-does-not-answer-the-closed-ticket")
        press("Escape")
        board_view("find-87-the-ticket-closed")
        window.quit()
        kept = object_on(endpoint, ticket_board, "obj_ticket")
        require((kept["rev"], kept["props"]) == (ticket["rev"], ticket["props"]), "the viewer changed the closed ticket")
        _, failures = status(log, ticket_stats)
        require(not failures, f"unexpected viewer diagnostics: {failures}")

        # A saved reply, read from a file: the 21.8 MB note opens and copies inside INSPECT_UI_MS of the window thread's
        # CPU each, and the clipboard gets its first COPY_BYTES whole, as the sheet says. GPUI's clipboard still copies
        # afterwards: a URL longer than a tile's line, whole. A title too long for the heading leaves the text, which
        # scrolls, and Copy in view, and Copy takes a click. Its two-byte characters are written as UTF-8, so that the
        # reply stays inside the 32 MiB a viewer reads.
        saved = box.scratch / "saved.ndjson"
        saved.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=dict(
            board=SAVED_BOARD, root="/synthetic", revision=1, objects=SAVED_CARDS)), ensure_ascii=False) + "\n",
            encoding="utf-8")
        require(saved.stat().st_size < 32 * 1024 * 1024, f"the saved reply is {saved.stat().st_size} bytes")
        saved_stats = receipt["viewers"]["find-inspect-saved"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("saved-viewer", viewer, "--reply", saved, "--board", SAVED_BOARD,
                                                  env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid

        def saved_board(image):
            headers = sum(match(rgb, "header") for rgb in image.crop((0, 0, window.width, window.canvas_height))
                          .reduce(4).getdata())
            require(headers >= 200, f"the saved board shows {headers} sampled header pixels")
            return dict(header_samples=headers, **footer(window, image))

        shot("find-36-a-saved-reply", saved_board)
        press("slash")
        typed("saved reply")
        finding("find-37-saved-reply", rows=1)
        press("Return")
        board_view("find-38-the-saved-reply", selected="centered")
        quiet(proc)
        before = ui_cpu_ms(pid)
        press("i")
        quiet(proc)
        inspect_ms = {"open": round(ui_cpu_ms(pid) - before, 1)}
        inspecting("find-39-i-inspects-21-8-mb")
        quiet(proc)
        before = ui_cpu_ms(pid)
        copied = time.monotonic()
        press("c")
        quiet(proc)
        inspect_ms["copy"] = round(ui_cpu_ms(pid) - before, 1)
        until("the first COPY_BYTES of the 21.8 MB note on the clipboard", proc,
              lambda: require(clipboard() == SAVED_NOTE[:COPY_BYTES], "not yet"))
        clipboard_ms = elapsed(copied)
        require(max(inspect_ms.values()) <= INSPECT_UI_MS,
                f"the window's thread took {inspect_ms} ms to inspect and copy 21.8 MB, over {INSPECT_UI_MS}")
        inspecting("find-39a-c-copies-its-first-4-mib")
        press("Escape")

        press("slash")
        typed("long link")
        finding("find-40-long-link", rows=1)
        press("Return")
        board_view("find-41-the-long-link", selected="centered")
        press("i")
        inspecting("find-42-i-inspects-the-long-link")
        press("c")
        until("the whole URL on the clipboard", proc, lambda: require(clipboard() == SAVED_URL, "not yet"))
        press("Escape")

        press("slash")
        typed("heading word")
        finding("find-43-heading-word", rows=1)
        press("Return")
        board_view("find-44-the-long-title", selected="centered")
        press("i")
        top = inspecting("find-45-a-long-title-keeps-the-text-and-copy-in-view")
        left, top_edge, right, bottom = inspector_state(window, window.capture())["text"]
        act("mousemove", "--window", window.id, (left + right) // 2, (top_edge + bottom) // 2,
            "click", "--repeat", 3, "--delay", 30, 5)
        inspecting("find-46-the-wheel-scrolls-its-text", other_text=top)
        copy = copy_button(window, window.capture())
        act("mousemove", "--window", window.id, *copy, "click", 1)
        until("the note under the long title on the clipboard", proc,
              lambda: require(clipboard() == SAVED_HEADING_NOTE, "not yet"))
        inspecting("find-47-a-click-on-copy-copies")
        press("Escape")

        # Copy takes a shape's text and an arrow's caption as written, which their tiles trim: their indentation, blank
        # line, CRLF line ends, and line end last, and also text of nothing but those, which the sheet shows as none.
        for step, (name, text) in enumerate((("written_shape", WRITTEN), ("written_arrow", WRITTEN),
                                              ("blank_shape", BLANK), ("blank_arrow", BLANK))):
            label = name.replace("_", "-")
            press("slash")
            typed(f"obj_{name}")
            finding(f"find-48{'abcd'[step]}-the-{label}", rows=1)
            press("Return", "i")
            inspecting(f"find-49{'abcd'[step]}-i-inspects-the-{label}")
            press("c")
            until(f"the {label}'s text as written on the clipboard", proc,
                  lambda: require(clipboard_bytes() == text.encode(), "not yet"))
            press("Escape")

        # As the review found it: in a window NARROW_WIDTH px wide, a title of 48 bytes, which the heading's two lines
        # no longer hold, showed above all of a 32 KiB note, 32,816 bytes in all. Wide, the heading holds the title, and
        # the text box shows the whole note, down to its last line of 64 Ms. Narrow, the box shows the title above the
        # text and counts it toward the 32 KiB it shows, so that the Ms go: at most 48 + 32,703 bytes. So it goes as the
        # window narrows, widens and narrows again, and Copy takes the whole note at any width.
        def size_to(width):
            """Make the window `width` px wide."""
            window.xdo("windowsize", "--sync", window.id, width, window.height)
            window.width = width
            geometry = window.xdo("getwindowgeometry", "--shell", window.id)
            require(int(re.search(rb"^WIDTH=(\d+)$", geometry, re.M)[1]) == width,
                    f"the viewer window did not take a width of {width}")

        def resize(name, width):
            """Make the window `width` px wide, and capture until the open inspector's panel fits it, laid out anew."""
            size_to(width)

            def fits(image):
                state = inspector_state(window, image)
                require(state is not None, "the inspector is closed")
                return dict(panel=state["panel"])

            shot(name, fits)

        def text_ends(step, titled):
            """Home, then End, in the open inspector: its text box shows the title above the text at its top if
            `titled`, else a line of the note, and the note's Ms at its bottom unless `titled`. Return how many columns
            of the box's first line, and of its last two, hold text."""
            seen = {}
            for key, end, shows in (("Home", "top", titled), ("End", "bottom", not titled)):
                press(key)

                def check(image):
                    state = inspector_state(window, image)
                    require(state is not None and state["tinted"] == 0, "no neutral inspector")
                    left, top, right, bottom = state["text"]
                    # Inside the box's 8 px padding.
                    lines = (left, top + 8, right, top + 26) if end == "top" else (left, bottom - 44, right, bottom - 8)
                    columns = inked_columns(image, lines)
                    require(columns >= 100 if shows else columns <= 20,
                            f"{window.width} px wide, {columns} columns of the text box's {end} hold text")
                    return dict(state, columns=columns)

                seen[end] = check(shot(f"{step}-{key.lower()}", check))["columns"]
            return seen

        wide = window.width
        press("slash")
        typed("narrow")
        finding("find-50-narrow", rows=1)
        press("Return")
        board_view("find-50a-the-narrow-note", selected="centered")
        press("i")
        narrow = [dict(width=wide, **text_ends("find-51-wide", titled=False))]
        for step, width in enumerate((NARROW_WIDTH, wide, NARROW_WIDTH)):
            name = f"find-5{2 + step}-{'narrow' if width == NARROW_WIDTH else 'wide'}"
            resize(f"{name}-{width}-px", width)
            narrow.append(dict(width=width, **text_ends(name, titled=width == NARROW_WIDTH)))
        press("c")
        until("the narrow note on the clipboard", proc, lambda: require(clipboard() == NARROW_NOTE, "not yet"))
        resize(f"find-54c-wide-again-{wide}-px", wide)
        press("Escape")

        # As the review found it: in a window QUERY_WIDTH px wide, an X typed into Find after 46 Ws changed no pixel.
        # The field showed its query by characters, not pixels, so the Ws ran past its right end, and the X and the
        # caret after them. The field moves its line left just so far that the caret shows at its end, and the X
        # typed at it.
        def query_end(name, before=None):
            """Capture until open Find's filter is the same in two captures in a row and shows the caret, a column of
            the ring's color as tall as a line of text, at the right end of where its text may show, with typed text
            right up to it; and, given `before`, the filter's pixels before the last key, other pixels next to the
            caret. Return the filter's pixels."""
            last = {}

            def check(image):
                state = switcher_state(window, image)
                require(state is not None, "Find is closed")
                left, _, right, _ = state["panel"]
                top, bottom = state["filter"]
                # The field's edge, the ring's color, then its 8 px padding, along its middle.
                ring = [x for x in range(left, right) if match(image.getpixel((x, (top + bottom) // 2)), "ring")]
                require(len(ring) >= 2, "Find's filter has no edge")
                area = (ring[0] + 9, top, ring[-1] - 8, bottom)
                crop = image.crop(area)
                previous, last["crop"] = last.get("crop"), crop
                require(previous is not None and identical(previous, crop), "the filter is still changing")
                columns = [[crop.getpixel((x, y)) for y in range(crop.height)] for x in range(crop.width)]
                caret = [x for x, column in enumerate(columns) if sum(match(rgb, "ring") for rgb in column) >= 15]
                require(caret, "no caret shows in Find's filter")
                # Where its text may show ends at the field's padding, or 8 px before what follows the text in the
                # field: Find's count.
                count = [x for x in range(caret[-1] + 1, crop.width) if max(map(min, columns[x])) >= 0x40]
                end = count[0] - 8 if count else crop.width
                require(end - 3 <= caret[-1] + 1 <= end,
                        f"the caret ends at column {caret[-1]}, not where the filter's text may show up to, {end}")
                ink = [x for x in range(caret[0]) if any(min(rgb) >= 0xc0 for rgb in columns[x])]
                require(ink and caret[0] - ink[-1] <= 6,
                        f"typed text ends at column {ink[-1] if ink else None}, short of the caret at {caret[0]}")
                seen = dict(area=list(area), text_end=end, caret=[caret[0], caret[-1]], last_ink=ink[-1],
                            inked_columns=len(ink), crop=crop)
                if before is not None:
                    require(before.size == crop.size, f"the filter is {crop.size}, not {before.size} as before")
                    diff = ImageChops.difference(before, crop)
                    changed = [x for x in range(crop.width) if diff.crop((x, 0, x + 1, crop.height)).getbbox()]
                    near = [x for x in changed if x >= caret[0] - 16]
                    require(near, f"none of the 16 columns before the caret changed, {len(changed)} others did")
                    seen.update(changed_columns=len(changed), changed_next_to_caret=len(near))
                return seen

            image = shot(name, lambda image: {key: value for key, value in check(image).items() if key != "crop"})
            return check(image)["crop"]

        size_to(QUERY_WIDTH)
        press("slash")
        finding(f"find-54d-find-{QUERY_WIDTH}-px-wide", rows=None, filtered=False)
        typed("W" * 46)
        ws = query_end(f"find-54e-{QUERY_WIDTH}-px-46-w")
        typed("X")
        query_end(f"find-54f-{QUERY_WIDTH}-px-46-w-then-x", before=ws)
        press("Escape")
        size_to(wide)

        # As the review found it: Amberlane and Cobaltlane both list Mooring, which Find matched by the first group that
        # listed it only. Each of LANE_QUERIES lists Mooring alone, by each group's title and by both at once, and Enter
        # jumps to it. Home then fits the board again, so that no tile lies under where the next capture looks for
        # the inspector's panel.
        for step, query in enumerate(LANE_QUERIES):
            press("slash")
            typed(query)
            finding(f"find-64{'abc'[step]}-{query.replace(' ', '-')}", rows=1)
            press("Return")
            board_view(f"find-65{'abc'[step]}-{query.replace(' ', '-')}-jumps-to-mooring", selected="centered")
            press("Home")

        # As the review found it: under an ask of 32,768 bytes, its question, its recommended option and the case for it,
        # the sheet showed the ask's state, 38 bytes more, and did not say that it showed only the start. The sheet
        # counts the state toward the 32 KiB it shows: wide, at each of TIMETABLE_WIDTHS px wide, and wide again, it
        # says above its text that it shows only the start, under its heading, what the ask is, where, and who asks it,
        # and End shows the state on the last line of its text. Copy takes all 32,768 bytes.
        press("slash")
        typed("timetable")
        finding("find-66-timetable", rows=1)
        press("Return", "i")
        timetable = []
        for step, width in enumerate((wide, *TIMETABLE_WIDTHS, wide)):
            if width != window.width:
                resize(f"find-67{'abcde'[step]}-timetable-{width}-px", width)
            press("End")

            def says_and_ends_on_its_state(image):
                state = inspector_state(window, image)
                require(state is not None and state["tinted"] == 0, "no neutral inspector")
                above = sheet_lines(image, state)
                require(above == 5, f"{window.width} px wide, the sheet shows {above} lines above its text, not 5")
                left, _, right, bottom = state["text"]
                # Inside the box's 8 px padding: its last line.
                columns = inked_columns(image, (left, bottom - 26, right, bottom - 8))
                require(columns >= 40, f"{window.width} px wide, the text box's last line has {columns} columns of text")
                return dict(state, lines_above_text=above, last_line_columns=columns)

            seen = says_and_ends_on_its_state(shot(f"find-68{'abcde'[step]}-timetable-end-{width}-px",
                                                   says_and_ends_on_its_state))
            timetable.append(dict(width=width, lines_above_text=seen["lines_above_text"],
                                  last_line_columns=seen["last_line_columns"]))
        press("c")
        until("the whole timetable ask on the clipboard", proc,
              lambda: require(clipboard_bytes() == TIMETABLE_COPY.encode(), "not yet"))
        press("Escape")

        # The sheet lays out the first 32 KiB of all it shows, options and members too, and says so. An ask whose
        # option's case is a 3,000-line log, as the review found it, and a group of 3,000 members open inside
        # INSPECT_UI_MS and copy whole; an ask whose case passes COPY_BYTES copies its first COPY_BYTES, cut on a
        # character. A note of 32 KiB whose plain text is 54,599 bytes shows its first 32 KiB, and says so. Above its
        # text, the sheet shows its heading, what the object is, and the notice. An ask whose asker's name is 256 KiB
        # opens inside INSPECT_UI_MS too, with the start of the name on one line.
        vast = VAST_COPY.encode()
        cut = next(end for end in range(COPY_BYTES, 0, -1) if vast[end] & 0xc0 != 0x80)
        heavy = {}
        for step, (name, query, lines, whole, says) in enumerate((
                ("log-ask", "build log", 5, LOG_COPY.encode(), "says-it-shows-the-start"),
                ("vast-ask", "vast log", 5, vast[:cut], "says-it-shows-the-start"),
                ("tabbed-note", "tabbed code", 4, TABBED_NOTE.encode(), "says-it-shows-the-start"),
                ("named-ask", "obj_named_ask", 4, NAMED_COPY.encode(), "shows-the-start-of-who-asks"),
                ("crowd", "crowd", 4, "\n".join(CROWD).encode(), "says-it-shows-the-start"))):
            press("slash")
            typed(query)
            finding(f"find-5{5 + step}-{name}", rows=1)
            press("Return")
            quiet(proc)
            before = ui_cpu_ms(pid)
            press("i")
            quiet(proc)
            heavy[name] = round(ui_cpu_ms(pid) - before, 1)

            def lines_above_its_text(image):
                state = inspector_state(window, image)
                require(state is not None and state["tinted"] == 0, "no neutral inspector")
                above = sheet_lines(image, state)
                require(above == lines, f"the sheet shows {above} lines above its text, not {lines}")
                return dict(state, lines_above_text=above)

            shot(f"find-5{5 + step}a-i-inspects-the-{name}-and-{says}", lines_above_its_text)
            press("c")
            until(f"the {name}'s copy on the clipboard", proc, lambda: require(clipboard_bytes() == whole, "not yet"))
            press("Escape")
        require(max(heavy.values()) <= INSPECT_UI_MS,
                f"the window's thread took {heavy} ms to inspect the asks, the group and the note, over {INSPECT_UI_MS}")
        window.quit()
        _, failures = status(log, saved_stats)
        require(not failures, f"unexpected viewer diagnostics: {failures}")

        # On a group of 599 members whose title is 128 KiB, Find holds the title once: the viewer's resident memory grows
        # by at most FIND_RSS_KIB as Find opens and as the title's last word matches the group and every member, and the
        # window's thread takes at most FIND_UI_MS of CPU to open Find and for each key. Enter on the second row jumps to
        # a member.
        convoy = box.scratch / "convoy.ndjson"
        convoy.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=dict(
            board=CONVOY_BOARD, root="/synthetic", revision=1, objects=CONVOY_CARDS))) + "\n", encoding="utf-8")
        convoy_stats = receipt["viewers"]["find-inspect-convoy"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("convoy-viewer", viewer, "--reply", convoy, "--board", CONVOY_BOARD,
                                                  env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid
        board_view("find-60-a-group-of-599-members")
        quiet(proc)
        rss = {"started": rss_kib(pid)}
        press("Home")
        board_view("find-60a-home-takes-the-first-key-and-draws-it-the-same")
        quiet(proc)
        rss["board"] = rss_kib(pid)
        before = ui_cpu_ms(pid)
        press("slash")
        quiet(proc)
        convoy_ms = {"open": round(ui_cpu_ms(pid) - before, 1), "keys": []}
        rss["open"] = rss_kib(pid)
        finding("find-61-find-on-599-members", rows=None, filtered=False)
        for key in "convoy":
            before = ui_cpu_ms(pid)
            press(key)
            quiet(proc)
            convoy_ms["keys"].append(round(ui_cpu_ms(pid) - before, 1))
        rss["typed"] = rss_kib(pid)

        def every_member(image):
            """Find lists the group and, after it, the members that only its title matches."""
            state = switcher_state(window, image)
            require(state is not None and len(state["rows"]) >= 5 and typed_ink(image, state) > 0,
                    "Find does not list the group's members by its title")
            return dict(panel=state["panel"], rows=state["rows"], focused=state["focused"])

        shot("find-62-convoy-lists-the-group-and-its-members", every_member)
        grown = max(rss["open"], rss["typed"]) - rss["board"]
        require(grown <= FIND_RSS_KIB, f"the viewer's resident memory grew by {grown} KiB with Find open: {rss}")
        require(max([convoy_ms["open"], *convoy_ms["keys"]]) <= FIND_UI_MS,
                f"Find took {convoy_ms} ms of the window thread's CPU on 599 members, over {FIND_UI_MS}")
        press("Down", "Return")
        board_view("find-63-enter-jumps-to-a-member", selected=(300, 200))
        window.quit()
        _, failures = status(log, convoy_stats)
        require(not failures, f"unexpected viewer diagnostics: {failures}")

        # On 599 cancelled asks that name one terminal whose name is 128 KiB, Find holds the name once: the viewer's
        # resident memory grows by at most FIND_RSS_KIB as Find opens and as the name's last word matches the terminal and
        # every ask, and the window's thread takes at most FIND_UI_MS of CPU to open Find and for each key. Page Down
        # twice and Page Up move the cursor FIND_PAGE rows at a time, to the last row in view, then the first, and Enter
        # selects the ask on its row, the terminal's being the first.
        voyager = box.scratch / "voyager.ndjson"
        voyager.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=dict(
            board=VOYAGER_BOARD, root="/synthetic", revision=1, objects=VOYAGER_CARDS))) + "\n", encoding="utf-8")
        voyager_stats = receipt["viewers"]["find-inspect-voyager"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("voyager-viewer", viewer, "--reply", voyager, "--board", VOYAGER_BOARD,
                                                  env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid
        board_view("find-70-599-asks-of-one-terminal")
        quiet(proc)
        voyager_rss = {"started": rss_kib(pid)}
        press("Home")
        board_view("find-70a-home-takes-the-first-key-and-draws-it-the-same")
        quiet(proc)
        voyager_rss["board"] = rss_kib(pid)
        before = ui_cpu_ms(pid)
        press("slash")
        quiet(proc)
        voyager_ms = {"open": round(ui_cpu_ms(pid) - before, 1), "keys": []}
        voyager_rss["open"] = rss_kib(pid)
        finding("find-71-find-on-599-asks", rows=None, filtered=False)
        for key in "voyager":
            before = ui_cpu_ms(pid)
            press(key)
            quiet(proc)
            voyager_ms["keys"].append(round(ui_cpu_ms(pid) - before, 1))
        voyager_rss["typed"] = rss_kib(pid)

        def paged(row):
            """Find lists more rows than it shows, with typed text, and the cursor on the row in view of index `row`,
            -1 for the last."""
            def check(image):
                state = switcher_state(window, image)
                require(state is not None and len(state["rows"]) >= FIND_PAGE and typed_ink(image, state) > 0,
                        "Find does not list the terminal's asks by its name")
                focused = range(len(state["rows"]))[row]
                require(state["focused"] == focused, f"the cursor is on row {state['focused']}, expected {focused}")
                return dict(panel=state["panel"], rows=state["rows"], focused=state["focused"])
            return check

        shot("find-72-voyager-lists-the-terminal-and-its-asks", paged(0))
        voyager_grown = max(voyager_rss["open"], voyager_rss["typed"]) - voyager_rss["board"]
        require(voyager_grown <= FIND_RSS_KIB,
                f"the viewer's resident memory grew by {voyager_grown} KiB with Find open on 599 asks: {voyager_rss}")
        require(max([voyager_ms["open"], *voyager_ms["keys"]]) <= FIND_UI_MS,
                f"Find took {voyager_ms} ms of the window thread's CPU on 599 asks, over {FIND_UI_MS}")
        press("Page_Down")
        shot("find-73-page-down-moves-a-page", paged(-1))
        press("Page_Down")
        shot("find-73a-page-down-moves-another-page", paged(-1))
        press("Page_Up")
        shot("find-73b-page-up-moves-a-page-back", paged(0))
        press("Return")
        # Row FIND_PAGE, after the terminal's, is ask FIND_PAGE - 1's.
        board_view("find-74-enter-selects-the-ask-on-the-paged-row", selected=(300, 150 + (FIND_PAGE - 1) % 10 * 10))
        window.quit()
        _, failures = status(log, voyager_stats)
        require(not failures, f"unexpected viewer diagnostics: {failures}")

        # On OVERLAP_CARDS, `go go` finds `2 mango go go` first, and Enter selects it, 320 × 180 at 50%; and the
        # window's thread takes at most FIND_UI_MS of CPU for each of five U+0301 typed into Find, which a title holds.
        overlap = box.scratch / "overlap.ndjson"
        overlap.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=dict(
            board=OVERLAP_BOARD, root="/synthetic", revision=1, objects=OVERLAP_CARDS))) + "\n", encoding="utf-8")
        overlap_stats = receipt["viewers"]["find-inspect-overlap"] = {"expected_failures": 0}
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("overlap-viewer", viewer, "--reply", overlap, "--board",
                                                  OVERLAP_BOARD, env=viewer_env))
        window = Window(box, display, proc)
        pid = proc.pid
        board_view("find-90-overlaps-and-marks")
        press("slash")
        typed("go go")
        finding("find-91-go-go", rows=2)
        press("Return")
        board_view("find-92-enter-selects-2-mango-go-go", selected=(160, 90))
        press("slash")
        finding("find-93-find-over-the-marks", rows=len(OVERLAP_CARDS), filtered=False)
        marks_ms = []
        for step in range(5):
            quiet(proc)
            before = ui_cpu_ms(pid)
            press("U0301")
            quiet(proc)
            marks_ms.append(round(ui_cpu_ms(pid) - before, 1))
            finding(f"find-94{'abcde'[step]}-u0301-finds-the-title-of-marks", rows=1)
            press("BackSpace")
        require(max(marks_ms) <= FIND_UI_MS,
                f"Find took {marks_ms} ms of the window thread's CPU for U+0301 over 8,192 marks, over {FIND_UI_MS}")
        press("Escape")
        window.quit()
        _, failures = status(log, overlap_stats)
        require(not failures, f"unexpected viewer diagnostics: {failures}")
        prove_request_limit(box, stack, viewer, saved, receipt)
        receipt["find_inspect"] = json.loads(box.normalize(json.dumps(dict(
            requests={method: methods.count(method) for method in sorted(set(methods))}, writes=0,
            clipboard_bytes=len(FIND_NOTE.encode()), perf_objects=len(perf_snapshot["objects"]),
            perf_matching_titles=matching, find_ui_ms=dict(open=opened, keys=keys, budget=FIND_UI_MS),
            resized_ask=dict(rev=flat["rev"], width=flat["frame"]["w"], status=flat["props"]["status"],
                             amber_pixels=0, reopened_by_i=True),
            saved_reply=dict(note_bytes=len(SAVED_NOTE), clipboard_bytes=COPY_BYTES, clipboard_ms=clipboard_ms,
                             url_chars=len(SAVED_URL), title_chars=len(SAVED_TITLE),
                             inspect_ui_ms=dict(inspect_ms, budget=INSPECT_UI_MS),
                             written_bytes=len(WRITTEN.encode()), blank_bytes=len(BLANK.encode()),
                             log_ask=dict(why_bytes=len(LOG_WHY), why_lines=LOG_WHY.count("\n") + 1,
                                          clipboard_bytes=len(LOG_COPY.encode())),
                             vast_ask=dict(why_bytes=len(VAST_WHY.encode()), clipboard_bytes=cut),
                             crowd=dict(members=len(CROWD), clipboard_bytes=len("\n".join(CROWD))),
                             tabbed_note=dict(markdown_bytes=len(TABBED_NOTE), plain_bytes=10_920 * 5 - 1),
                             named_ask=dict(asker_bytes=len(VAST_ASKER)),
                             heavy_inspect_ui_ms=dict(heavy, budget=INSPECT_UI_MS),
                             narrow=dict(title_bytes=len(NARROW_TITLE), note_bytes=len(NARROW_NOTE),
                                         shown_bytes_at_most=len(NARROW_TITLE) + len(NARROW_NOTE) - 65,
                                         text_box_columns=narrow),
                             lanes=dict(queries=list(LANE_QUERIES), rows_each=1),
                             timetable=dict(copy_bytes=len(TIMETABLE_COPY.encode()), widths=timetable)),
            ticket=dict(rev=ticket["rev"], status=ticket["props"]["status"], archived=ticket["props"]["archived"],
                        lines_above_text=4, clipboard_bytes=len(TICKET_COPY.encode()), answered=False),
            convoy=dict(members=len(CONVOY_MEMBERS), title_bytes=len(CONVOY_TITLE), rss_kib=rss,
                        first_key_kib=rss["board"] - rss["started"], grown_kib=grown, budget_kib=FIND_RSS_KIB,
                        find_ui_ms=dict(convoy_ms, budget=FIND_UI_MS)),
            voyager=dict(asks=len(VOYAGER_CARDS) - 1, name_bytes=len(VOYAGER_NAME), rss_kib=voyager_rss,
                         first_key_kib=voyager_rss["board"] - voyager_rss["started"], grown_kib=voyager_grown,
                         budget_kib=FIND_RSS_KIB, find_ui_ms=dict(voyager_ms, budget=FIND_UI_MS),
                         page_rows=FIND_PAGE, page_keys=["Page_Down", "Page_Down", "Page_Up", "Return"],
                         selected=f"obj_a{FIND_PAGE - 1:03d}"),
            overlap=dict(go_go_selects="obj_mango", marks=8192, find_ui_ms=dict(keys=marks_ms, budget=FIND_UI_MS))))))


EDIT_TILE = "obj_edit"
EDIT_GROUP = "obj_edit_group"
EDIT_MEMBERS = ("obj_edit_left", "obj_edit_right")
EDIT_FRAME = (120, 100, 144, 120)
EDIT_GROUP_FRAME = (404, 176, 220, 216)
EDIT_MEMBER_FRAMES = ((428, 232, 104, 72), (536, 300, 64, 68))
EDIT_SMALL = (352, 436, 30, 28)
EDIT_SHAPE = "obj_edit_shape"
EDIT_SHAPE_FRAME = (432, 70, 104, 58)
EDIT_EMPTY_GROUP = "obj_edit_empty_group"
EDIT_EMPTY_FRAME = (70, 372, 120, 88)
EDIT_ARROW_GROUP = "obj_edit_arrow_group"
EDIT_ARROW_GROUP_FRAME = (678, 290, 108, 114)
EDIT_ARROW = "obj_edit_arrow"
EDIT_ARROW_POINTS = ((692, 352), (752, 386))
EDIT_CARDS = [
    card(EDIT_TILE, "note", EDIT_FRAME, 5, 1, title="Move and resize", markdown=""),
    card(EDIT_GROUP, "group", EDIT_GROUP_FRAME, 0, 1, title="Move us together", members=list(EDIT_MEMBERS), padding=24),
    *(card(id, "note", rect, 2, 1, title=id.removeprefix("obj_edit_"), markdown="")
      for id, rect in zip(EDIT_MEMBERS, EDIT_MEMBER_FRAMES)),
    card("obj_fit_origin", "note", (0, 0, 40, 40), 2, 1, title="Fit origin", markdown=""),
    card("obj_fit_extent", "note", (760, 480, 40, 40), 2, 1, title="Fit extent", markdown=""),
    card("obj_edit_small", "note", EDIT_SMALL, 2, 1, title="Small", markdown=""),
    card(EDIT_SHAPE, "shape", EDIT_SHAPE_FRAME, 8, 1, kind="rect", fill="solid"),
    ask("obj_edit_ask", (652, 96, 128, 110), "Keep the drawer open?", [("keep", "Keep it open", None)]),
    card(EDIT_EMPTY_GROUP, "group", EDIT_EMPTY_FRAME, 0, 1, title="Empty group", members=[]),
    card(EDIT_ARROW_GROUP, "group", EDIT_ARROW_GROUP_FRAME, 0, 1, title="Arrow only", members=[EDIT_ARROW]),
    card(EDIT_ARROW, "arrow", (692, 352, 60, 34), 1, 1,
         **dict(zip(("from", "to"), (dict(point=point) for point in EDIT_ARROW_POINTS)))),
]


def translated(rect, delta):
    x, y, w, h = rect
    return x + delta[0], y + delta[1], w, h


def near_frame(frame, rect):
    # X11's scaled pointer coordinates need not land on integer board coordinates.
    return set(frame) == set("xywh") and all(abs(frame[key] - value) < 0.05 for key, value in zip("xywh", rect))


class CanvasEdits:
    def __init__(self, name, receipt, window, endpoint, board, requests, section="edit"):
        self.name, self.receipt, self.window = name, receipt, window
        self.endpoint, self.board, self.requests = endpoint, board, requests
        self.detail = receipt[section][name] = {"checkpoints": {}}
        self.proc = window.process
        self.started = time.monotonic()
        self.count = 0

    def snapshot(self):
        return rpc(self.endpoint, "board.get", board=self.board)

    def writes(self):
        # The note editor reads a long note whole with object.get, which writes nothing.
        return [req for req in self.requests() if req["method"] not in (*READS, "board.list", "object.get")]

    def unchanged(self, label, before=None):
        time.sleep(SETTLE_S)
        require(len(self.writes()) == self.count, f"{label}: unexpected viewer writes {self.writes()[self.count:]}")
        if before is not None:
            require(self.snapshot() == before, f"{label}: authoritative snapshot changed")
        self.detail["checkpoints"][label] = dict(writes=self.count, revision=before["revision"] if before else None)

    def sent(self, method):
        self.count += 1

        def probe():
            writes = self.writes()
            require(len(writes) == self.count and writes[-1]["method"] == method,
                    f"expected write {self.count} to be {method}, got {[r['method'] for r in writes]}")
            return writes[-1]

        return until(f"{self.name} {method}", self.proc, probe)

    def changed(self, label, before, expected):
        frames = {row["id"]: row["frame"] for row in before["objects"]}
        untouched = frames.keys() - expected.keys()

        def probe():
            after = self.snapshot()
            require(after["opening"] == before["opening"] and after["revision"] > before["revision"],
                    f"{label}: no new revision on the same opening")
            seen = {row["id"]: row["frame"] for row in after["objects"]}
            require(seen.keys() == frames.keys() and all(seen[id] == frames[id] for id in untouched)
                    and all(near_frame(seen[id], rect) for id, rect in expected.items()),
                    f"{label}: wrong frames {seen}, expected edits {expected}")
            return after

        after = until(label, self.proc, probe)
        self.detail["checkpoints"][label] = dict(writes=self.count, revision=after["revision"],
                                                 host_after_ms=elapsed(self.started), changed=expected)
        return after

    def update(self, before, id, rect):
        req = self.sent("object.update")
        params = req["params"]
        row = next(row for row in before["objects"] if row["id"] == id)
        require({key: params.get(key) for key in ("board", "opening", "id", "rev")} ==
                dict(board=self.board, opening=before["opening"], id=id, rev=row["rev"]),
                f"edit was not scoped to the gesture's starting object: {req}")
        require(set(params) == {"board", "opening", "id", "rev", "frame", "overlap", "viewer", "step"}
                and params["overlap"] == "allow" and near_frame(params["frame"], rect),
                f"edit did not request the gesture's frame: {req}")
        require(isinstance(params.get("viewer"), str) and params["viewer"] and
                type(params.get("step")) is int and params["step"] > 0, f"edit did not name a viewer step: {req}")
        return req

    def replay(self, action, step):
        req = self.sent(f"board.{action}")
        require(req["params"] == dict(board=self.board, viewer=step["viewer"], step=step["step"]),
                f"{action} did not replay the intended step: {req}")

    def act(self, *args):
        self.started = time.monotonic()
        self.window.xdo(*args)

    def mouse(self, point, *args):
        self.act("mousemove", "--window", self.window.id, *point, *args)

    def drag(self, point, dx, dy):
        x, y = point
        self.mouse(point, "mousedown", 1, "mousemove", "--window", self.window.id, x + dx, y + dy, "mouseup", 1)

    @staticmethod
    def point(rect, dx, dy):
        return 80 + rect[0] + dx, 48 + rect[1] + dy

    def look(self, label, rect, *, selected=True, knobs=None, drawer=False, stale=None, members=()):
        x, y = self.point(rect, 0, 0)
        w, h = rect[2:]

        def check(image):
            require(not scrimmed(self.window, image), "a modal is open")
            width = self.window.width - (300 if drawer else 0)
            ring = canvas_outline(image, width, self.window.canvas_height)
            if selected:
                require(ring is not None and max(abs(a - b) for a, b in zip(ring, (x, y, x + w, y + h))) <= 2,
                        f"selection {ring} does not outline {(x, y, w, h)}")
            else:
                require(ring is None, f"unexpected selection at {ring}")
            if not selected or members:
                for tile in members or (rect,):
                    at = self.point(tile, tile[2] // 2, tile[3] - 8)
                    require(any(match(image.getpixel(at), color) for color in ("body", "header")),
                            f"tile body not drawn at {at}")
            if drawer:
                require(drawer_state(self.window, image) is not None, "drawer is closed")
            else:
                require(match(image.getpixel((self.window.width - 12, self.window.canvas_height - 8)), "background"),
                        "drawer is open")
            samples = []
            if knobs is not None:
                for ix in (0, w // 2, w):
                    for iy in (0, h // 2, h):
                        if (ix, iy) == (w // 2, h // 2):
                            continue
                        cx, cy = x + ix, y + iy
                        dx = -1 if ix == 0 else 1 if ix == w else 0
                        dy = -1 if iy == 0 else 1 if iy == h else 0
                        if knobs and dx and dy:
                            rgb = image.getpixel((cx, cy))
                            require(min(rgb) >= 250, f"not a white handle at {(cx, cy)}: {rgb}")
                            face = image.crop((cx - 1, cy - 1, cx + 2, cy + 2))
                            require(all(max(abs(a - b) for a, b in zip(pixel, rgb)) <= 4 for pixel in face.getdata()),
                                    f"handle at {(cx, cy)} has no square face")
                            for px, py in ((cx - 4, cy), (cx + 3, cy), (cx, cy - 4), (cx, cy + 3)):
                                require(match(image.getpixel((px, py)), "selected"),
                                        f"handle has no border at {(px, py)}")
                            if not dx or not dy:
                                edge = ((cx - 4, cy - (dy > 0)), (cx + 4, cy - (dy > 0))) if not dx else (
                                    (cx - (dx > 0), cy - 4), (cx - (dx > 0), cy + 4))
                                require(all(match(image.getpixel(p), "selected") for p in edge),
                                        f"the selection does not go on past the 7 px of the handle at {(cx, cy)}")
                            samples.append(dict(point=(cx, cy), rgb=rgb))
                        else:
                            outside = image.getpixel((cx + 2 * dx, cy + 2 * dy))
                            require(match(outside, "background"), f"unexpected handle at {(cx, cy)}: {outside}")
            return dict(rect=(x, y, w, h), selection=ring, handles=samples, drawer=drawer,
                        **(footer(self.window, image, stale) if stale is not None else {}))

        return frame(self.window, self.receipt, f"edit-{self.name}-{label}", check, self.started)

    def modal(self, label, kind):
        def check(image):
            state = switcher_state(self.window, image) if kind == "Find" else inspector_state(self.window, image)
            require(state is not None, f"{kind} did not open")
            return dict(modal=kind)

        frame(self.window, self.receipt, f"edit-{self.name}-{label}", check, self.started)


def prove_unfitted_group_moves(run, current):
    delta = (12, 18)
    for label, id, original in (("empty group", EDIT_EMPTY_GROUP, EDIT_EMPTY_FRAME),
                                ("arrow-only group", EDIT_ARROW_GROUP, EDIT_ARROW_GROUP_FRAME)):
        moved = translated(original, delta)
        before = {id: original}
        after = {id: moved}
        if id == EDIT_ARROW_GROUP:
            arrow = next(row for row in current["objects"] if row["id"] == EDIT_ARROW)
            before[EDIT_ARROW] = tuple(arrow["frame"][key] for key in "xywh")
            after[EDIT_ARROW] = translated(before[EDIT_ARROW], delta)

        def check_arrow(snapshot, offset):
            if id == EDIT_ARROW_GROUP:
                arrow = next(row for row in snapshot["objects"] if row["id"] == EDIT_ARROW)
                for name, (x, y) in zip(("from", "to"), EDIT_ARROW_POINTS):
                    point = arrow["props"][name]["point"]
                    require(abs(point[0] - x - offset[0]) < 0.05 and abs(point[1] - y - offset[1]) < 0.05,
                            f"{label}: {name} end at {point}, expected {(x + offset[0], y + offset[1])}")

        run.drag(run.point(original, 32, 18), *delta)
        step = run.update(current, id, moved)["params"]
        current = run.changed(f"{label} move", current, after)
        check_arrow(current, delta)
        run.look(f"{id}-moved", moved)
        run.act("key", "ctrl+z")
        run.replay("undo", step)
        current = run.changed(f"{label} undo", current, before)
        check_arrow(current, (0, 0))
        run.look(f"{id}-restored", original)
    return current


def prove_edit_socket(run, wire, root):
    current = run.snapshot()
    require(current.get("opening"), "the edit fixture has no named opening")
    original = EDIT_FRAME
    pid = run.proc.pid
    perf = run.detail["perf"] = dict(ui_budget_ms=50, preview_ui_ms={})

    def preview(label, rect, point):
        before = ui_cpu_ms(pid)
        run.mouse(point)
        run.look(label, rect)
        spent = ui_cpu_ms(pid) - before
        perf["preview_ui_ms"][label] = round(spent, 1)
        require(spent < perf["ui_budget_ms"], f"{label} used {spent:.1f} ms of viewer UI CPU")

    run.look("01-fit", original, selected=False, knobs=False)
    run.mouse(run.point(original, 38, 64), "click", 1)
    run.look("02-click-selects-with-handles", original, knobs=True)
    run.unchanged("click", current)
    resting = perf["calm_idle"] = idle(pid)

    midpoint = run.point(original, 38, 64)
    run.started = time.monotonic()
    run.window.drag(midpoint, (midpoint[0] + 52, midpoint[1] - 26))
    run.look("03-space-pans", translated(original, (52, -26)), knobs=True)
    run.unchanged("space drag", current)
    run.act("key", "Home")
    fitted = run.look("04-fit-again", original)

    run.mouse(midpoint, "mousedown", 1)
    run.mouse((midpoint[0] + 2, midpoint[1]))
    run.unchanged("under threshold", current)
    under = run.look("05-under-threshold", original)
    canvas = (0, 0, run.window.width, run.window.canvas_height)
    require(ImageChops.difference(fitted.crop(canvas), under.crop(canvas)).getbbox() is None,
            "the drag moved the selection before crossing the threshold")
    moved = translated(original, (48, 36))
    preview("06-provisional-move", moved, run.point(moved, 38, 64))
    time.sleep(SETTLE_S)
    resting_preview = perf["preview_idle"] = idle(pid)
    require(resting_preview["cpu_ms"] <= resting["cpu_ms"] + IDLE_SLACK_MS
            and resting_preview["slices"] <= 2 * resting["slices"] + IDLE_SLACK_SLICES,
            f"stationary preview took {resting_preview} at idle, against {resting} before the drag")
    run.unchanged("provisional move", current)
    run.act("mouseup", 1)
    move = run.update(current, EDIT_TILE, moved)["params"]
    current = run.changed("move", current, {EDIT_TILE: moved})
    run.look("07-move-persisted", moved, knobs=True)

    candidate = translated(moved, (-64, 66))
    run.mouse(run.point(moved, 38, 64), "mousedown", 1)
    run.mouse(run.point(candidate, 38, 64))
    run.look("08-before-escape", candidate)
    run.act("key", "Escape")
    run.look("09-escape-restores-selection", moved, knobs=True)
    run.act("mouseup", 1)
    run.unchanged("escape", current)

    x, y, w, h = moved
    grown = (x, y, w + 36, h + 24)
    run.mouse(run.point(moved, w, h), "mousedown", 1)
    preview("09a-provisional-resize", grown, run.point(grown, grown[2], grown[3]))
    run.unchanged("provisional resize", current)
    run.act("key", "Escape")
    run.act("mouseup", 1)
    run.look("09b-escape-restores-size", moved, knobs=True)
    run.unchanged("escape resize", current)
    run.drag(run.point(moved, w, h), 36, 24)
    run.update(current, EDIT_TILE, grown)
    current = run.changed("corner resize", current, {EDIT_TILE: grown})
    run.look("10-bottom-right-resize", grown, knobs=True)
    x, y, w, h = grown
    narrowed = (x + 28, y, w - 28, h)
    run.drag(run.point(grown, -4, h // 2), 28, 0)
    run.update(current, EDIT_TILE, narrowed)
    current = run.changed("left edge resize", current, {EDIT_TILE: narrowed})
    run.look("11-left-edge-resize-from-hit-radius", narrowed, knobs=True)
    x, y, w, h = narrowed
    clamped = (x, y, 32, 24)
    run.drag(run.point(narrowed, w, h), -w - 6, -h - 6)
    clamp = run.update(current, EDIT_TILE, clamped)["params"]
    require(clamp["step"] > move["step"] and clamp["viewer"] == move["viewer"], "edits did not build one viewer history")
    current = run.changed("minimum size", current, {EDIT_TILE: clamped})
    run.look("12-clamped-and-no-handles-below-28px", clamped, knobs=False)

    run.act("keydown", "Control_L", "keydown", "z")
    run.replay("undo", clamp)
    current = run.changed("held undo exactly once", current, {EDIT_TILE: narrowed})
    run.look("13-held-undo-one-step", narrowed, knobs=True)
    run.window.xdo("sleep", HOLD_S, "keyup", "z", "keyup", "Control_L")
    run.unchanged("held undo", current)

    run.act("key", "slash")
    run.modal("14-find-open", "Find")
    run.act("key", "ctrl+z", "ctrl+shift+z")
    run.unchanged("find shortcuts", current)
    run.act("key", "Escape", "i")
    run.modal("15-inspector-open", "inspector")
    run.act("key", "ctrl+z", "ctrl+shift+z")
    run.unchanged("inspector shortcuts", current)
    run.act("key", "Escape", "h")
    run.look("16-drawer-no-handles", narrowed, knobs=False, drawer=True)
    run.drag(run.point(narrowed, 38, 64), 50, -46)
    run.drag(run.point(narrowed, w - 4, h // 2), 30, 28)
    run.act("key", "ctrl+z", "ctrl+shift+z")
    run.look("17-drawer-blocks-gestures", narrowed, knobs=False, drawer=True)
    run.unchanged("drawer gestures and shortcuts", current)
    run.act("key", "Escape")
    run.look("18-back-on-canvas", narrowed, knobs=True)
    run.act("key", "ctrl+shift+z")
    run.replay("redo", clamp)
    current = run.changed("redo", current, {EDIT_TILE: clamped})
    run.look("19-redo", clamped, knobs=False)

    run.mouse(run.point(EDIT_SMALL, 15, 14), "click", 1)
    run.look("19a-handles-at-28px", EDIT_SMALL, knobs=True)
    x, y, w, h = EDIT_SMALL
    grown_small = (x, y, w, h + 36)
    run.drag(run.point(EDIT_SMALL, w, h), -16, 36)
    run.update(current, "obj_edit_small", grown_small)
    current = run.changed("preserve initially smaller width", current, {"obj_edit_small": grown_small})
    run.look("19b-small-width-preserved", grown_small, knobs=True)

    delta = (36, 24)
    group = translated(EDIT_GROUP_FRAME, delta)
    members = tuple(translated(rect, delta) for rect in EDIT_MEMBER_FRAMES)
    run.mouse(run.point(EDIT_GROUP_FRAME, 32, 18), "mousedown", 1)
    run.mouse(run.point(group, 32, 18))
    run.look("20-provisional-group-and-members", group, members=members)
    run.unchanged("provisional group", current)
    run.act("mouseup", 1)
    grouped = run.update(current, EDIT_GROUP, group)["params"]
    current = run.changed("group move", current, {EDIT_GROUP: group, **dict(zip(EDIT_MEMBERS, members))})
    run.look("21-group-move-persisted", group, members=members)
    run.act("key", "ctrl+z")
    run.replay("undo", grouped)
    current = run.changed("group undo", current, {EDIT_GROUP: EDIT_GROUP_FRAME,
                                                  **dict(zip(EDIT_MEMBERS, EDIT_MEMBER_FRAMES))})
    run.look("22-group-undo-is-one-step", EDIT_GROUP_FRAME, members=EDIT_MEMBER_FRAMES)

    delta = (52, 19)
    shape = translated(EDIT_SHAPE_FRAME, delta)
    run.drag(run.point(EDIT_SHAPE_FRAME, 28, 30), *delta)
    run.update(current, EDIT_SHAPE, shape)
    current = run.changed("drag an exposed shape", current, {EDIT_SHAPE: shape})
    run.look("22a-shape-moved", shape, knobs=True)
    current = prove_unfitted_group_moves(run, current)

    candidate = translated(clamped, (-74, 54))
    authoritative = translated(clamped, (26, -52))
    run.mouse(run.point(clamped, 16, 12), "mousedown", 1)
    run.mouse(run.point(candidate, 16, 12))
    run.look("23-drag-before-host-edit", candidate)
    rpc(run.endpoint, "object.update", board=run.board, id=EDIT_TILE, frame=dict(zip("xywh", authoritative)))
    current = run.changed("external move", current, {EDIT_TILE: authoritative})
    run.look("24-host-edit-cancels-drag", authoritative)
    run.act("mouseup", 1)
    run.unchanged("conflict observed during drag", current)

    candidate = translated(authoritative, (-80, 50))
    run.mouse(run.point(authoritative, 16, 12), "mousedown", 1)
    run.mouse(run.point(candidate, 16, 12))
    run.look("25-drag-before-host-reopens", candidate)
    wire.hold_downstream()
    rpc(run.endpoint, "board.close", board=run.board)
    require(rpc(run.endpoint, "board.open", root=str(root))["board"] == run.board, "easld did not reopen the edit board")
    reopened = run.snapshot()
    require(reopened["opening"] != current["opening"] and fields(reopened) == fields(current),
            "reopen did not preserve the objects with a new opening")

    run.act("mouseup", 1)
    refused = run.update(current, EDIT_TILE, candidate)

    def refusal():
        replies = [payload for kind, payload in wire.downstream_held()
                   if kind == "reply" and payload["id"] == refused["id"]]
        require(len(replies) == 1, "the host has not replied to the gesture")
        return replies[0]

    reply = until("old-opening release refused", run.proc, refusal)
    require(reply.get("ok") is False and reply["error"]["code"] == "conflict", f"host took a stale gesture: {reply}")
    wire.release_downstream()
    run.look("26-stale-commit-rolls-back", authoritative)
    run.unchanged("conflict at commit", reopened)
    run.detail["refusal"] = dict(method=refused["method"], code=reply["error"]["code"])
    delta = (18, 12)
    final = translated(authoritative, delta)
    run.drag(run.point(authoritative, 16, 12), *delta)
    step = run.update(reopened, EDIT_TILE, final)["params"]
    current = run.changed("move in reopened board", reopened, {EDIT_TILE: final})
    run.look("27-editing-in-the-new-opening", final)
    run.unchanged("accepted after reopen", current)
    return final, step["viewer"]


def prove_edit(box, viewer, easld, receipt, save):
    root = box.scratch / "edit-board"
    root.mkdir()
    board = seed(box.home, root, EDIT_CARDS)
    box.identities[board] = "<edit-board>"
    remote = box.scratch / "edit-remote"
    endpoint = remote / ".local" / "state" / "easl" / "easl.sock"
    endpoint.parent.mkdir(mode=0o700, parents=True)
    bin_dir = box.scratch / "edit-bin"
    bin_dir.mkdir(mode=0o700)
    calls, traffic = box.scratch / "edit-calls.jsonl", box.scratch / "edit-traffic.jsonl"
    save_json(bin_dir / "ssh.json", dict(calls=str(calls), traffic=str(traffic), home=str(remote), prefix=SSH_ARGS,
                                         sockets={SSH_SOCKET_WORDS[None]: str(endpoint)}))
    fake_ssh = bin_dir / "ssh"
    fake_ssh.write_text(f"#!{sys.executable}{FAKE_SSH}", encoding="utf-8")
    fake_ssh.chmod(0o700)
    with ExitStack() as stack:
        stack.enter_context(box.daemon("edit-easld", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the edit board")
        display, env = software_display(box, stack)
        proxy = box.scratch / "edit.sock"
        wire = LiveWire(proxy, endpoint).start(box, stack)
        with box.child("edit-socket", viewer, "--socket", proxy, "--board", board, env=env) as (proc, _):
            run = CanvasEdits("socket", receipt, Window(box, display, proc), endpoint, board,
                              lambda: [p for _, kind, p in wire.records() if kind == "request"])
            original, socket_viewer = prove_edit_socket(run, wire, root)
            run.window.quit()
            run.detail["writes"] = run.writes()
        save()

        def relay_traffic():
            return [json.loads(line) for line in traffic.read_text().splitlines()] if traffic.exists() else []

        env = dict(env, PATH=f"{bin_dir}:{os.defpath}")
        with box.child("edit-ssh", viewer, "--ssh", SSH_TARGET, "--board", board, env=env) as (proc, _):
            run = CanvasEdits("ssh", receipt, Window(box, display, proc), endpoint, board,
                              lambda: [row["request"] for row in relay_traffic()])
            current = run.snapshot()
            run.look("01-fit-from-persisted-socket-edits", original, selected=False, knobs=False)
            run.act("key", "ctrl+z")
            run.unchanged("new viewer cannot undo socket edit", current)
            delta = (64, 54)
            moved = translated(original, delta)
            run.drag(run.point(original, 16, 12), *delta)
            step = run.update(current, EDIT_TILE, moved)["params"]
            require(step["viewer"] != socket_viewer, "the socket and ssh windows used the same viewer history")
            current = run.changed("relay move", current, {EDIT_TILE: moved})
            run.look("02-moved-through-relay", moved)
            run.act("key", "ctrl+z")
            run.replay("undo", step)
            current = run.changed("relay undo", current, {EDIT_TILE: original})
            run.look("03-undone-through-relay", original)
            run.act("key", "ctrl+shift+z")
            run.replay("redo", step)
            current = run.changed("relay redo", current, {EDIT_TILE: moved})
            run.look("04-redone-through-relay", moved)

            candidate = translated(moved, (-72, 48))
            run.mouse(run.point(moved, 16, 12), "mousedown", 1)
            run.mouse(run.point(candidate, 16, 12))
            run.look("05-drag-before-relay-stops", candidate)
            calls_before_retry = [json.loads(line) for line in calls.read_text().splitlines()]
            require(len(calls_before_retry) == 1, "expected a single relay before retry")
            os.kill(calls_before_retry[0]["pid"], signal.SIGKILL)
            run.look("06-lost-link-rolls-back", moved, stale=True, knobs=False)
            run.act("mouseup", 1, "key", "ctrl+z")
            run.unchanged("disconnected drag and undo", current)
            run.act("key", "r")
            run.look("07-reconnect-keeps-host-geometry", moved, stale=False, knobs=False)
            run.act("key", "ctrl+z")
            run.unchanged("reconnect clears viewer history", current)
            run.window.quit()
            run.detail["writes"] = run.writes()
        relays = [json.loads(line) for line in calls.read_text().splitlines()]
        require([call["args"] for call in relays] == [SSH_ARGS + [SSH_SOCKET_WORDS[None]]] * 2, f"relay calls: {relays}")
        write_pids = {row["pid"] for row in relay_traffic() if row["request"]["method"] not in (*READS, "board.list")}
        require(write_pids == {relays[0]["pid"]}, "a retry sent edits or started an extra relay")
        require(all(not Path(f"/proc/{relay['pid']}").exists() for relay in relays), "a relay outlived its viewer")
        run.detail["relay"] = dict(args=relays[0]["args"], writes=run.count, reaped=True, reconnects=1)


NOTES_KEEP = "obj_notes_keep"
NOTES_KEEP_FRAME = (60, 60, 180, 110)
# A new note is 280 × 160, centered in the fitted canvas: board (400, 260) is its middle, at 100%.
NOTES_NEW_FRAME = (260, 180, 280, 160)
# A note longer than the 400 characters of it that board.get lists, and the text that a paste brings into it.
NOTES_LONG = "obj_notes_long"
NOTES_LONG_FRAME = (580, 60, 180, 110)
NOTES_LONG_TEXT = "".join(f"Line {n:02d} of a note the host lists only the start of.\n" for n in range(14)) + "End é."
NOTES_PASTED = " [pasted\nfrom the clipboard]"
# The long note as another open board holds it, which sorts first by ID: the same ID, revision and listed start, but
# another tail, which no read or save of this board's note may take.
NOTES_FOREIGN_TEXT = NOTES_LONG_TEXT[:400] + "Another board's tail."
# The long note's tail that its board's restored file holds, at the revision that the host held before it closed.
NOTES_RESTORED_TEXT = NOTES_LONG_TEXT[:400] + "A restored tail."
NOTES_CARDS = [
    card(NOTES_KEEP, "note", NOTES_KEEP_FRAME, 2, 1, title="Keep", markdown="keep this"),
    card(NOTES_LONG, "note", NOTES_LONG_FRAME, 2, 1, title="Long", markdown=NOTES_LONG_TEXT),
    card("obj_fit_origin", "note", (0, 0, 40, 40), 2, 1, title="Fit origin", markdown=""),
    card("obj_fit_extent", "note", (760, 480, 40, 40), 2, 1, title="Fit extent", markdown=""),
]
NOTES_UI_MS = 50


class NoteEdits(CanvasEdits):
    """Drives the note editor and Delete in a viewer window, and reads what the host and the wire recorded."""

    def __init__(self, name, receipt, window, endpoint, board, requests):
        super().__init__(name, receipt, window, endpoint, board, requests, section="notes")
        self.detail["perf"] = dict(ui_budget_ms=NOTES_UI_MS, ui_ms={})

    def note(self, id):
        """Note `id` as the host holds it, or None while it holds none."""
        return next((row for row in self.snapshot()["objects"] if row["id"] == id), None)

    def checkpoint(self, label, **detail):
        self.detail["checkpoints"][label] = dict(writes=self.count, host_after_ms=elapsed(self.started), **detail)

    def holds(self, label, id, **props):
        """Waits until the host holds note `id` with each of `props`."""
        def probe():
            row = self.note(id)
            require(row is not None, f"{label}: {id} is not on the board")
            seen = {key: row["props"].get(key) for key in props}
            require(seen == props, f"{label}: {id} has {seen}, expected {props}")
            return row

        row = until(label, self.proc, probe)
        self.checkpoint(label, rev=row["rev"])
        return row

    def whole(self, label, id, markdown):
        """Waits until the host holds note `id` with all of `markdown`, as object.get reads it in this board: board.get
        lists only the start of a long note, and another board can hold a note with the same ID."""
        def probe():
            held = rpc(self.endpoint, "object.get", board=self.board, id=id)["object"]["props"].get("markdown") or ""
            require(held == markdown, f"{label}: {id} holds {len(held)} characters, not the {len(markdown)} expected")

        until(label, self.proc, probe)
        self.checkpoint(label, characters=len(markdown))

    def save_whole(self, label, note, opening, markdown, keys=("ctrl+Return",)):
        """The request that saving all of `markdown` over long note `note` wrote, once the host holds it whole: after
        `keys`, or after what the caller did if none."""
        def settle():
            request = self.sent("object.update")
            self.whole(label, note["id"], markdown)
            return request

        params = self.timed(label, keys, settle)["params"]
        require({key: params.get(key) for key in ("board", "opening", "id", "rev")} ==
                dict(board=self.board, opening=opening, id=note["id"], rev=note["rev"]) and
                params.get("props") == dict(markdown=markdown) and
                set(params) == {"board", "opening", "id", "rev", "props", "viewer", "step"},
                f"unexpected long note update: {dict(params, props=sorted(params.get('props', {})))}")
        return params

    def gone(self, label, id):
        def probe():
            require(self.note(id) is None, f"{label}: {id} is still on the board")

        until(label, self.proc, probe)
        self.checkpoint(label)

    def arrived(self, label, before):
        """The one object the host holds now that `before` lacked."""
        known = {row["id"] for row in before["objects"]}

        def probe():
            fresh = [row for row in self.snapshot()["objects"] if row["id"] not in known]
            require(len(fresh) == 1, f"{label}: {len(fresh)} new objects")
            return fresh[0]

        row = until(label, self.proc, probe)
        self.checkpoint(label, id=row["id"], rev=row["rev"])
        return row

    def editor(self, label):
        def check(image):
            require(scrimmed(self.window, image), "the note editor is not open")
            return dict(editor=True)

        frame(self.window, self.receipt, f"notes-{self.name}-{label}", check, self.started)

    def typed(self, text):
        self.act("type", "--delay", 25, text)

    def timed(self, label, keys, settle):
        """Presses `keys`, if any, then `settle`s: the viewer's window thread must spend under NOTES_UI_MS on both."""
        before = ui_cpu_ms(self.proc.pid)
        if keys:
            self.act("key", "--delay", 20, *keys)
        result = settle()
        spent = ui_cpu_ms(self.proc.pid) - before
        self.detail["perf"]["ui_ms"][label] = round(spent, 1)
        require(spent < NOTES_UI_MS, f"{label} used {spent:.1f} ms of viewer UI CPU")
        return result

    def create(self, before, title, text):
        """The request and the note that saving a new note with `title` and `text` wrote."""
        def settle():
            request = self.sent("object.create")
            note = self.arrived(f"create {title}", before)
            self.look(f"created-{title}", NOTES_NEW_FRAME)
            return request, note

        request, note = self.timed(f"create {title}", ["ctrl+Return"], settle)
        params = request["params"]
        require(set(params) == {"board", "opening", "viewer", "step", "type", "props", "frame"}
                and params["board"] == self.board and params["opening"] == before["opening"]
                and params["type"] == "note" and params["props"] == dict(title=title, markdown=text)
                and near_frame(params["frame"], NOTES_NEW_FRAME), f"unexpected create: {request}")
        require(isinstance(params["viewer"], str) and type(params["step"]) is int and params["step"] > 0,
                f"create did not name a viewer step: {request}")
        require(note["type"] == "note" and note["props"].get("title") == title and note["props"]["markdown"] == text
                and near_frame(note["frame"], NOTES_NEW_FRAME), f"the host holds {note}")
        return params, note

    def save(self, label, note, opening, keys=("ctrl+Return",), **props):
        """The request that saving the editor's `props` over `note` with `keys` wrote, once the host holds them."""
        def settle():
            request = self.sent("object.update")
            self.holds(label, note["id"], **props)
            return request

        request = self.timed(label, list(keys), settle)
        params = request["params"]
        require({key: params.get(key) for key in ("board", "opening", "id", "rev", "props")} ==
                dict(board=self.board, opening=opening, id=note["id"], rev=note["rev"],
                     props=props) and
                set(params) == {"board", "opening", "id", "rev", "props", "viewer", "step"},
                f"unexpected note update: {request}")
        return params

    def delete(self, label, key, id, opening):
        def settle():
            request = self.sent("object.delete")
            self.gone(label, id)
            return request

        params = self.timed(label, [key], settle)["params"]
        require(set(params) == {"board", "opening", "id", "viewer", "step"} and params["id"] == id
                and params["board"] == self.board and params["opening"] == opening, f"unexpected delete: {params}")
        return params

    def undo(self, label, chord, action, step, settle):
        def done():
            self.replay(action, step)
            return settle()

        return self.timed(label, [chord], done)


def notes_history(run, create, edit, delete, id, created, edited):
    """Undo the delete, the edit, and the create, then redo them, each one step on the host."""
    run.undo("undo delete", "ctrl+z", "undo", delete, lambda: run.holds("undo delete", id, markdown=edited))
    run.look("undo-delete-restores", NOTES_NEW_FRAME, selected=False)
    run.undo("undo edit", "ctrl+z", "undo", edit, lambda: run.holds("undo edit", id, markdown=created))
    run.undo("undo create", "ctrl+z", "undo", create, lambda: run.gone("undo create", id))
    run.look("undo-create-removes", NOTES_KEEP_FRAME, selected=False)
    run.undo("redo create", "ctrl+shift+z", "redo", create, lambda: run.holds("redo create", id, markdown=created))
    run.undo("redo edit", "ctrl+y", "redo", edit, lambda: run.holds("redo edit", id, markdown=edited))
    run.undo("redo delete", "ctrl+shift+z", "redo", delete, lambda: run.gone("redo delete", id))


def prove_notes_socket(run, wire, root, clipboard):
    current = run.snapshot()
    opening = current.get("opening")
    require(opening, "the notes fixture has no named opening")
    pid = run.proc.pid
    perf = run.detail["perf"]
    run.look("01-fit", NOTES_KEEP_FRAME, selected=False)
    calm = perf["calm_idle"] = idle(pid)

    # Board shortcuts type into the editor or do nothing there, and Esc leaves it without a write.
    run.act("key", "ctrl+shift+n")
    run.editor("02-new-note-editor")
    keys = ["Tab", "Delete", "BackSpace", "Home", "space", "ctrl+z", "ctrl+shift+z", "ctrl+y", "ctrl+n", "ctrl+f",
            "slash", "b", "q", "e", "r", "1", "h", "i", "Return"]
    before = ui_cpu_ms(pid)
    run.typed("q b r 1 h")
    run.act("key", "--delay", 20, *keys)
    # Software rendering may still be drawing the typed keys: the editor is idle once that ends.
    quiet(run.proc)
    spent = ui_cpu_ms(pid) - before
    perf["typing_ui_ms_per_key"] = round(spent / (len("q b r 1 h") + len(keys)), 2)
    require(perf["typing_ui_ms_per_key"] < NOTES_UI_MS, f"typing took {perf['typing_ui_ms_per_key']} ms a key")
    run.editor("03-board-keys-stay-in-the-editor")
    editing = perf["editor_idle"] = idle(pid)
    require(editing["cpu_ms"] <= calm["cpu_ms"] + IDLE_SLACK_MS
            and editing["slices"] <= 2 * calm["slices"] + IDLE_SLACK_SLICES,
            f"an idle editor took {editing}, against {calm} before it opened")
    run.unchanged("typing in the editor", current)
    run.act("key", "Escape")
    run.look("04-escape-discards-the-new-note", NOTES_KEEP_FRAME, selected=False)
    run.unchanged("escape a new note", current)

    run.act("key", "ctrl+shift+n")
    run.editor("05-new-note")
    run.typed("Groceries")
    run.act("key", "Return")
    run.typed("milk q")
    run.act("key", "shift+Return")
    run.typed("eggs")
    run.unchanged("composing a new note", current)
    created_text, edited_text = "milk q\neggs", "milk q\nbread"
    create, note = run.create(current, "Groceries", created_text)
    id = note["id"]

    run.act("key", "e")
    run.editor("06-edit-note")
    run.act("key", "--delay", 20, *["BackSpace"] * 4)
    run.typed("bread")
    edit = run.save("edit", note, opening, markdown=edited_text)
    require(edit["viewer"] == create["viewer"] and edit["step"] > create["step"], "edits did not build one history")
    run.look("07-edited-note-stays-selected", NOTES_NEW_FRAME)

    for label, keys in (("escape an edit", ["e", "z", "z", "Escape"]), ("save no change", ["e", "ctrl+Return"])):
        before = run.snapshot()
        run.act("key", "--delay", 20, *keys)
        run.look(f"08-{label.replace(' ', '-')}", NOTES_NEW_FRAME)
        run.unchanged(label, before)

    delete = run.delete("delete", "Delete", id, opening)
    run.look("09-deleted-and-deselected", NOTES_KEEP_FRAME, selected=False)
    notes_history(run, create, edit, delete, id, created_text, edited_text)

    # A long note, which the host lists only the start of, and another board holds with the same ID, revision and
    # start: `e` reads this board's whole with object.get, and Save writes the whole note back with what was typed and
    # pasted, in one undoable step. A paste waits on a stalled clipboard owner without holding up typing, and a Save
    # pressed meanwhile goes on once the paste lands.
    def reads():
        return [p for _, kind, p in wire.records() if kind == "request" and p["method"] == "object.get"]

    def read_whole(label, before, markdown):
        """Waits for the viewer's next object.get after `before` of them, and the host's reply with all of `markdown`."""
        def probe():
            asked = reads()
            require(len(asked) == before + 1, f"{label}: {len(asked) - before} object.get reads")
            require(asked[-1]["params"] == dict(board=run.board, id=NOTES_LONG),
                    f"{label}: unexpected read {asked[-1]}")
            replies = [p for _, kind, p in wire.records() if kind == "reply" and p["id"] == asked[-1]["id"]]
            require(len(replies) == before + 1 and replies[-1].get("ok") is True
                    and replies[-1]["result"]["object"]["props"]["markdown"] == markdown, f"{label}: no whole reply yet")

        until(label, run.proc, probe)
        run.checkpoint(label, reads=before + 1)
        # The reply on the wire has yet to reach the editor, which takes no typing until it has.
        time.sleep(SETTLE_S)

    listed = run.note(NOTES_LONG)
    require(listed["props"]["markdown"] == NOTES_LONG_TEXT[:400] + "…",
            f"the host lists {len(listed['props']['markdown'])} characters of the long note")
    owner, resume = clipboard_owner(clipboard, NOTES_PASTED)
    run.mouse(run.point(NOTES_LONG_FRAME, 60, 70), "click", 1)
    run.look("long-01-selected", NOTES_LONG_FRAME)
    before = run.snapshot()
    asked = len(reads())
    run.act("key", "e")
    read_whole("long note read whole", asked, NOTES_LONG_TEXT)
    run.editor("long-02-editor")
    run.typed(" typed")
    os.kill(owner.pid, signal.SIGSTOP)
    run.act("key", "ctrl+v")
    run.typed(" more")
    run.act("key", "ctrl+Return")
    run.editor("long-03-save-waits-for-a-stalled-paste")
    run.unchanged("save waits for the paste", before)
    # That one Save goes on by itself once the paste lands, and saves once.
    resume()
    edited = NOTES_LONG_TEXT + " typed" + NOTES_PASTED + " more"
    long_edit = run.save_whole("long note edit", listed, opening, edited, keys=())
    run.unchanged("one save after the paste")
    run.look("long-04-saved", NOTES_LONG_FRAME)
    run.undo("undo long note edit", "ctrl+z", "undo", long_edit,
             lambda: run.whole("undo long note edit", NOTES_LONG, NOTES_LONG_TEXT))
    run.undo("redo long note edit", "ctrl+shift+z", "redo", long_edit,
             lambda: run.whole("redo long note edit", NOTES_LONG, edited))
    require(len(reads()) == asked + 1, "saving and replaying the long note read it again")

    # The host changes the long note under the editor: Save reads it again and writes nothing over the agent's text,
    # which the next Save replaces with the user's.
    asked = len(reads())
    run.act("key", "e")
    read_whole("long note read again", asked, edited)
    run.editor("long-05-editor-again")
    run.typed("!")
    agents = edited + " (agent)"
    rpc(run.endpoint, "object.update", board=run.board, id=NOTES_LONG, props=dict(markdown=agents))
    changed = run.note(NOTES_LONG)
    until("the viewer reads the agent's revision", run.proc, lambda: require(any(
        kind == "reply" and isinstance(p.get("result"), dict) and any(
            row["id"] == NOTES_LONG and row["rev"] == changed["rev"] for row in p["result"].get("objects", ()))
        for _, kind, p in wire.records()), "not yet"))
    before = run.snapshot()
    run.act("key", "ctrl+Return")
    read_whole("changed long note read again", asked + 1, agents)
    run.editor("long-06-changed-on-the-host-keeps-the-draft")
    run.unchanged("save over a changed long note", before)
    run.save_whole("replace the changed long note", changed, opening, edited + "!")
    run.look("long-07-replaced", NOTES_LONG_FRAME)

    # Keys typed while a paste waits act as if it had landed when Ctrl+V was pressed: `ab`, a paste of `⛄`, two
    # Backspaces, which take `⛄` and `b` once it lands, though they showed `ab` going while it waited, and `XY` save
    # `aXY`.
    snow, resume = clipboard_owner(clipboard, "⛄", "snowman")
    os.kill(snow.pid, signal.SIGSTOP)
    before = run.snapshot()
    run.act("key", "ctrl+shift+n")
    run.editor("snow-01-new-note")
    run.typed("Snow")
    run.act("key", "Return")
    run.typed("ab")
    run.act("key", "ctrl+v")
    run.act("key", "--delay", 20, "BackSpace", "BackSpace")
    run.typed("XY")
    run.editor("snow-02-the-paste-waits")
    run.unchanged("typing around a stalled paste", before)
    resume()
    owns(clipboard, snow, "⛄")
    time.sleep(0.4)
    snowed, note = run.create(before, "Snow", "aXY")
    run.undo("undo snow", "ctrl+z", "undo", snowed, lambda: run.gone("undo snow", note["id"]))

    # An agent's edit while the editor is open: the host refuses the stale save, the viewer reads the board again,
    # and the draft stays until Esc.
    run.mouse(run.point(NOTES_KEEP_FRAME, 60, 70), "click", 1)
    keep = run.holds("keep before the agent", NOTES_KEEP, markdown="keep this")
    run.look("10-keep-selected", NOTES_KEEP_FRAME)
    run.act("key", "e")
    run.editor("11-editing-keep")
    run.typed(" mine")
    wire.mute_events(True)
    rpc(run.endpoint, "object.update", board=run.board, id=NOTES_KEEP, props=dict(markdown="the agent's"))
    reads = sum(1 for _, kind, p in wire.records() if kind == "request" and p["method"] == "board.get")
    run.act("key", "ctrl+Return")
    refused = run.sent("object.update")
    require(refused["params"]["rev"] == keep["rev"] and refused["params"]["props"] == dict(markdown="keep this mine"),
            f"unexpected stale save: {refused}")

    def refusal():
        replies = [p for _, kind, p in wire.records() if kind == "reply" and p["id"] == refused["id"]]
        require(replies and replies[-1].get("ok") is False and replies[-1]["error"]["code"] == "conflict",
                f"the host has not refused the stale save: {replies[-1:]}")
        again = sum(1 for _, kind, p in wire.records() if kind == "request" and p["method"] == "board.get")
        require(again > reads, "the viewer did not read the board again after the refusal")

    until("stale save refused", run.proc, refusal)
    wire.mute_events(False)
    run.editor("12-refused-save-keeps-the-draft")
    run.holds("agent's text kept", NOTES_KEEP, markdown="the agent's")
    run.act("key", "Escape")
    run.look("13-escape-after-refusal", NOTES_KEEP_FRAME)
    run.unchanged("escape after the refusal", run.snapshot())
    run.detail["refusal"] = dict(method=refused["method"], code="conflict")

    gone = run.delete("backspace", "BackSpace", NOTES_KEEP, opening)
    run.undo("undo backspace", "ctrl+z", "undo", gone, lambda: run.holds("undo backspace", NOTES_KEEP,
                                                                        markdown="the agent's"))

    # A board the host closes keeps the draft, sends nothing, and takes it once it reopens.
    run.act("key", "ctrl+shift+n")
    run.editor("14-draft-before-close")
    run.typed("Offline")
    rpc(run.endpoint, "board.close", board=run.board)
    until("board closed", run.proc, lambda: require(any(
        kind == "event" and p.get("event") == "board.closed" for _, kind, p in wire.records()), "no board.closed yet"))
    run.act("key", "ctrl+Return")
    run.unchanged("save on a closed board")
    run.editor("15-closed-board-keeps-the-draft")
    require(rpc(run.endpoint, "board.open", root=str(root))["board"] == run.board, "easld did not reopen the board")
    reopened = run.snapshot()
    require(reopened["opening"] != opening, "the board reopened in the same opening")
    until("reopened board read", run.proc, lambda: require(any(
        kind == "reply" and isinstance(p.get("result"), dict) and p["result"].get("opening") == reopened["opening"]
        for _, kind, p in wire.records()), "the viewer has not read the reopened board"))
    later, note = run.create(reopened, "Offline", "")
    run.undo("undo create after reopen", "ctrl+z", "undo", later, lambda: run.gone("undo reopened create", note["id"]))

    def held_since(label, mark):
        """The host's reply that the wire holds back since `mark` in its records, once it does."""
        def probe():
            held = [p for _, kind, p in wire.records()[mark:] if kind == "held"]
            require(held, f"{label}: nothing held yet")
            return held[0]

        return until(label, run.proc, probe)

    def delivered(label, mark, event):
        """Waits until the viewer has had the host's `event` of its board since `mark` in the wire's records."""
        until(label, run.proc, lambda: require(any(
            kind == "event" and p.get("event") == event and p.get("board") == run.board
            for _, kind, p in wire.records()[mark:]), f"{label}: no {event} yet"))

    def read_since(label, mark, id, opening, markdown, reads=1):
        """Waits until the viewer has read note `id` of its board `reads` times since `mark` in the wire's records, the
        last once it had read the board's `opening`, and the host's reply to that holds all of `markdown`. Returns the
        replies that reached the viewer."""
        def probe():
            records = wire.records()[mark:]
            opened = [i for i, (_, kind, p) in enumerate(records) if kind == "reply"
                      and isinstance(p.get("result"), dict) and p["result"].get("opening") == opening]
            asked = [(i, p) for i, (_, kind, p) in enumerate(records)
                     if kind == "request" and p["method"] == "object.get"]
            require(len(asked) == reads and all(p["params"] == dict(board=run.board, id=id) for _, p in asked),
                    f"{label}: object.get reads {[p['params'] for _, p in asked]}")
            require(opened and asked[-1][0] > opened[0], f"{label}: no read since the viewer read the opening")
            replies = [p for _, kind, p in records if kind == "reply" and p["id"] == asked[-1][1]["id"]]
            require(len(replies) == reads and replies[-1].get("ok") is True
                    and replies[-1]["result"]["object"]["props"]["markdown"] == markdown,
                    f"{label}: no whole reply yet")
            return replies

        replies = until(label, run.proc, probe)
        run.checkpoint(label, reads=reads)
        # The reply on the wire has yet to reach the editor, which takes no keys for the note until it has.
        time.sleep(SETTLE_S)
        return replies

    # A Save's verdict that reaches the viewer after the host closed the board, while a paste waits: the editor stays
    # for the paste, reads the note again once the board reopens, and the next Save writes what the paste brought.
    late, resume = clipboard_owner(clipboard, " pasted late", "late")
    run.mouse(run.point(NOTES_KEEP_FRAME, 60, 70), "click", 1)
    keep = run.holds("keep before the late verdict", NOTES_KEEP, markdown="the agent's")
    run.look("late-01-keep-selected", NOTES_KEEP_FRAME)
    run.act("key", "e")
    run.editor("late-02-editing-keep")
    run.typed(" saved")
    os.kill(late.pid, signal.SIGSTOP)
    mark = len(wire.records())
    wire.gate_next_reply("object.update")
    run.act("key", "ctrl+Return")
    saving = run.sent("object.update")
    require(saving["params"]["rev"] == keep["rev"] and saving["params"]["props"] == dict(markdown="the agent's saved"),
            f"unexpected save before the late verdict: {saving}")
    verdict = held_since("the save's verdict held", mark)
    require(verdict["id"] == saving["id"] and verdict.get("ok") is True, f"the host did not take the save: {verdict}")
    rpc(run.endpoint, "board.close", board=run.board)
    delivered("board closed under the save", mark, "board.closed")
    # The viewer stops waiting for the Save, and the editor takes keys again.
    time.sleep(SETTLE_S)
    run.act("key", "ctrl+v")
    time.sleep(SETTLE_S)
    wire.release()
    time.sleep(SETTLE_S)
    run.editor("late-03-the-saved-verdict-keeps-the-editor-for-the-paste")
    resume()
    owns(clipboard, late, " pasted late")
    time.sleep(0.4)
    run.unchanged("the late verdict and the paste write nothing")
    require(rpc(run.endpoint, "board.open", root=str(root))["board"] == run.board, "easld did not reopen the board")
    again = run.snapshot()
    saved = run.holds("the save before the late verdict", NOTES_KEEP, markdown="the agent's saved")
    read_since("keep read again on the reopened board", mark, NOTES_KEEP, again["opening"], "the agent's saved")
    run.editor("late-04-the-draft-stays-on-the-reopened-board")
    run.save("save the late paste", saved, again["opening"], markdown="the agent's saved pasted late")
    run.unchanged("one save of the late paste")

    # A read from an opening that has ended goes nowhere: the long note's first read waits at the wire while the host
    # closes the board, the board's file is restored with another tail at the note's revision, and the board reopens.
    # The editor reads the note again from the new opening, and Save writes over the restored tail.
    run.mouse(run.point(NOTES_LONG_FRAME, 60, 70), "click", 1)
    run.look("restored-01-long-selected", NOTES_LONG_FRAME)
    listed = run.note(NOTES_LONG)
    old = rpc(run.endpoint, "object.get", board=run.board, id=NOTES_LONG)["object"]["props"]["markdown"]
    mark = len(wire.records())
    wire.gate_next_reply("object.get")
    run.act("key", "e")
    held_since("the long note's first read held", mark)
    rpc(run.endpoint, "board.close", board=run.board)
    delivered("board closed under the read", mark, "board.closed")
    path = clipboard.box.home / "boards" / f"{run.board}.json"
    stored = json.loads(path.read_text(encoding="utf-8"))
    note = next(row for row in stored["objects"] if row["id"] == NOTES_LONG)
    require(note["rev"] == listed["rev"] and note["props"]["markdown"] == old,
            f"the closed board's file holds the long note at revision {note['rev']}, not {listed['rev']}")
    note["props"]["markdown"] = NOTES_RESTORED_TEXT
    publish(path, stored)
    require(rpc(run.endpoint, "board.open", root=str(root))["board"] == run.board, "easld did not reopen the board")
    restored = run.snapshot()
    row = next(row for row in restored["objects"] if row["id"] == NOTES_LONG)
    require(row["rev"] == listed["rev"] and row["props"] == listed["props"],
            f"the restored long note is not listed as before, at the same revision: {row}")
    delivered("board reopened under the read", mark, "board.opened")
    wire.release()
    replies = read_since("restored long note read again", mark, NOTES_LONG, restored["opening"], NOTES_RESTORED_TEXT,
                         reads=2)
    require(replies[0]["result"]["object"]["props"]["markdown"] == old, "the held read did not carry the old tail")
    run.unchanged("a read from the closed opening writes nothing")
    run.editor("restored-02-read-again-from-the-new-opening")
    run.typed("!")
    run.save_whole("save over the restored note", row, restored["opening"], NOTES_RESTORED_TEXT + "!")
    run.look("restored-03-saved", NOTES_LONG_FRAME)
    run.unchanged("one save over the restored note")
    return create["viewer"]


# A note, a group, and a rectangle and a text shape, whose text `e` edits at the caret, a note whose text another
# client wrote with a CRLF line break, one with a `\r` and a `\n` an `X` apart, one whose letters are cut, one that a
# paste waits for while its read cannot set up its connection, one longer than typing may make a note, one exactly as
# long as it may, one whose letter is cut as each way a write can fail does, an empty note, one of `A` and one of
# `keep`, which pastes and Ctrl+Shift+X edit, and a shape of a kind that the wire does not name, between the notes that
# fit the canvas at 100%.
TEXT_NOTE, TEXT_GROUP, TEXT_MEMBER = "obj_text_note", "obj_text_group", "obj_text_member"
TEXT_BOX, TEXT_PLAIN, TEXT_CRLF = "obj_text_box", "obj_text_plain", "obj_text_crlf"
TEXT_CR, TEXT_CUTS = "obj_text_cr", "obj_text_cuts"
TEXT_SLOW, TEXT_FULL, TEXT_REFUSALS = "obj_text_slow", "obj_text_full", "obj_text_refusals"
TEXT_SWAP, TEXT_BANG, TEXT_KEEP = "obj_text_swap", "obj_text_bang", "obj_text_keep"
TEXT_DIAMOND, TEXT_BRIM = "obj_text_diamond", "obj_text_brim"
TEXT_NOTE_FRAME = (60, 60, 240, 140)
TEXT_MEMBER_FRAME = (380, 116, 120, 64)
# The group fits its member with its padding of 24, and its 32-unit title band above.
TEXT_GROUP_FRAME = (356, 60, 168, 144)
TEXT_BOX_FRAME = (60, 300, 200, 100)
TEXT_PLAIN_FRAME = (380, 300, 200, 60)
TEXT_CRLF_FRAME = (600, 60, 160, 100)
TEXT_CR_FRAME = (600, 190, 160, 70)
TEXT_CUTS_FRAME = (600, 290, 160, 70)
TEXT_SLOW_FRAME = (380, 390, 100, 70)
TEXT_FULL_FRAME = (490, 390, 100, 70)
TEXT_REFUSALS_FRAME = (600, 390, 160, 70)
TEXT_DIAMOND_FRAME = (60, 420, 120, 60)
TEXT_SWAP_FRAME = (60, 215, 110, 70)
TEXT_BANG_FRAME = (190, 215, 110, 70)
TEXT_KEEP_FRAME = (380, 215, 120, 70)
TEXT_BRIM_FRAME = (200, 420, 100, 60)
TEXT_NOTE_TEXT = "àlpha gamma\nsecond liné"
TEXT_CRLF_TEXT = "one\r\ntwo"
TEXT_CR_TEXT = "one\rX\ntwo"
# A byte past the 1 MiB that typing or a paste may take a note to, as another client may write one.
TEXT_FULL_TEXT = "x" * ((1 << 20) + 1)
# A paste of two lines, the second past the 1 KiB that a title takes of one.
TEXT_TWO_LINES = "first\n" + "x" * 1100
# A paste of two lines past the 1 MiB that a note holds, of which the read keeps only how long it is and the start.
TEXT_HUGE_TWO_LINES = "short\n" + "x" * (1 << 20)
# Two pastes of it make Find's query 1,400 bytes long, past the 1 KiB that a field of one line takes of one paste.
TEXT_SEVEN_HUNDRED = "0123456789" * 70
# A first line of 1,023 bytes, one short of the 1 KiB that a title takes, its CRLF, and a second line past 1 MiB.
TEXT_CRLF_TITLE_PASTE = "a" * 1023 + "\r\n" + "x" * ((1 << 20) + 1)
# A note's text of 900 KiB, in lines, which the review of r10 typed over while four pastes waited.
TEXT_900_KIB = "abcdefg\n" * (900 * 1024 // 8)
# A note's text of the 1 MiB that typing or a paste may take a note to, to the byte.
TEXT_BRIM_TEXT = "x" * (1 << 20)
TEXT_CARDS = [
    card(TEXT_NOTE, "note", TEXT_NOTE_FRAME, 2, 1, title="Caret", markdown=TEXT_NOTE_TEXT),
    card(TEXT_GROUP, "group", TEXT_GROUP_FRAME, 0, 1, title="Team", members=[TEXT_MEMBER], padding=24),
    card(TEXT_MEMBER, "note", TEXT_MEMBER_FRAME, 2, 1, title="Member", markdown=""),
    card(TEXT_BOX, "shape", TEXT_BOX_FRAME, 3, 1, kind="rect", text="Box label"),
    card(TEXT_PLAIN, "shape", TEXT_PLAIN_FRAME, 3, 1, kind="text", text="Plain text"),
    card(TEXT_CRLF, "note", TEXT_CRLF_FRAME, 2, 1, title="Team", markdown=TEXT_CRLF_TEXT),
    card(TEXT_CR, "note", TEXT_CR_FRAME, 2, 1, title="Lone", markdown=TEXT_CR_TEXT),
    card(TEXT_CUTS, "note", TEXT_CUTS_FRAME, 2, 1, title="Cuts", markdown="abc"),
    card(TEXT_SLOW, "note", TEXT_SLOW_FRAME, 2, 1, title="Slow", markdown="hold"),
    card(TEXT_FULL, "note", TEXT_FULL_FRAME, 2, 1, title="Full", markdown=TEXT_FULL_TEXT),
    card(TEXT_REFUSALS, "note", TEXT_REFUSALS_FRAME, 2, 1, title="Refusals", markdown="xyz"),
    card(TEXT_SWAP, "note", TEXT_SWAP_FRAME, 2, 1, title="Swap", markdown=""),
    card(TEXT_BANG, "note", TEXT_BANG_FRAME, 2, 1, title="Bang", markdown="A"),
    card(TEXT_KEEP, "note", TEXT_KEEP_FRAME, 2, 1, title="Keep", markdown="keep"),
    card(TEXT_DIAMOND, "shape", TEXT_DIAMOND_FRAME, 3, 1, kind="diamond", text="Diamond"),
    card(TEXT_BRIM, "note", TEXT_BRIM_FRAME, 2, 1, title="Brim", markdown=TEXT_BRIM_TEXT),
    card("obj_fit_origin", "note", (0, 0, 40, 40), 2, 1, title="Fit origin", markdown=""),
    card("obj_fit_extent", "note", (760, 480, 40, 40), 2, 1, title="Fit extent", markdown=""),
]
# The color behind selected text.
SELECTED_TEXT = THEME["selectedText"]


def prove_text_editing(box, viewer, endpoint, receipt, stack, display, env):
    """`e` on a note, a group, and a rectangle and a text shape: keys move the caret, select, and edit in the middle of
    the text, Copy and Cut reach the clipboard and Paste brings it back, and each Save writes only the title or the text
    as one undoable step. A group's title takes a paste's first line only, also the start of one far past what a note
    holds, and of one whose first line of 1,023 bytes ends in a CRLF; a vowel sign typed at the left edge of its field,
    which joins the letter before it, shows that letter with it. `e` on a shape of a kind the wire does not name
    edits nothing. On a note with a CRLF line break, End stops before it, typing what is selected goes past it, and text
    typed at the start of what a waiting paste replaces stays; a dead key's accent composed over a selection, which X11
    deletes as the window loses the keyboard, leaves the selection as it was. Keys typed while a paste waits act as if
    it had landed when Ctrl+V was pressed: Backspace after one takes what it brings, and the `X` that it took from
    between a `\\r` and a `\\n` while the paste waited comes back there, as does the `X` cut from between them. Cuts
    that the clipboard never takes come back whole, in the order of the text, `b` in its place in the text of `ac` cut
    after it, one whose write a later Cut takes the place of at once, and a Save asked for after a refused Cut, while
    a paste waits, writes what the paste brings once it lands. A paste that typing replaced while it waits on an owner
    that has stopped holds up neither the next paste, which reads the clipboard anew, nor the Save after it, and that
    owner's late answer writes nothing; a paste that a later paste replaced stays replaced though text typed before the
    later one parts them; and Ctrl+Shift+X cuts nothing. A paste after the window that owns the clipboard takes it anew
    reads the new text, and a paste past four reads that wait on stopped owners reads its own owner's text at once, the
    oldest giving way. In an empty note, a waiting paste of `AB` stays under Home, Ctrl+Shift+Home and Delete, which
    take its `A`; Backspace while a paste waits takes back the Save that waited for it, but not a Save after it, nor one
    that it erases nothing for once the paste lands; keys step over and erase an `e` and its combining acute whole; and
    Ctrl+A and a key in 900 KiB while four pastes wait take well under 50 ms of the window's thread, and let go of the
    pastes, whose read stops. The inspector says Copied only once the clipboard took its text. Find's query edits at
    its caret too, and in it and the switcher's filter a waiting paste lands where it was
    asked for; in Find, a paste after a copy reads what was copied, while the one before it still waits for the owner
    that has stopped, and they land in the order asked for; Ctrl+A and Ctrl+V after a waiting paste over the query's
    start, end or all of it replaces what that paste brings; Ctrl+A after a Cut that the clipboard refuses selects its
    text too; and a Cut of all of a query of 1,400 bytes that the clipboard never takes brings all of it back. A Cut's
    text comes back whichever way its write fails: the clipboard's owner refuses it, the read back cannot set up its
    connection, or the read back's last reply comes past the 2 s that a write has. A paste whose read cannot set up its
    connection gives up within its 4 s, and the Save that waited for it is not sent. A note longer than typing may make
    one, all cut, shows no `!` while its text may come back, and takes `!` in place of all of it once the text is back.
    A paste of `!` that waits under Ctrl+A over a title of `言葉` 30 times lands without splitting a character, and
    Ctrl+A in an empty title takes in what a waiting paste
    brings. A note's text with a `\\r` on its own, cut and pasted back, keeps it, as does a paste past 1 MiB that comes
    a piece at a time, whose `\\r\\n` become `\\n` across its pages. In Find, text typed inside what a waiting paste
    replaces stays after what it brings, also when another paste waited inside it, and Home and Delete after it then
    take what the paste brings; text typed over all of an empty query with a paste waiting in it replaces what the
    paste brings; a lone `\\r` at the end of a paste's first line stays; and Return after a paste waits for it, then
    chooses from what it matches. The viewer's hold answers TARGETS with TIMESTAMP and SAVE_TARGETS, converts both, and
    writes None over the target it does not offer in a MULTIPLE, and over that of a pair that names the MULTIPLE's own
    property; it refuses a read for a time past the server's, serves one at the server's time and at CurrentTime, and
    keeps the clipboard through reads at CurrentTime, and two at once, while another client holds the X server; and it
    converts each of 65 and of 200 pairs of a MULTIPLE. A clipboard manager that asks a quitting viewer for a Cut's
    text with MULTIPLE keeps it, also one that says it is done at once and asks only once another client has read the
    text, and one that says None first, as Plasma's does, then asks and takes the clipboard; and a viewer quits in time
    though the clipboard manager it would hand its text to has stopped."""
    root = box.scratch / "text-board"
    root.mkdir()
    board = seed(box.home, root, TEXT_CARDS)
    box.identities[board] = "<text-board>"
    require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the text board")
    wire = LiveWire(box.scratch / "text.sock", endpoint).start(box, stack)
    viewer_env = own_auth(box, env, "notes-text")
    with box.child("notes-text", viewer, "--socket", box.scratch / "text.sock", "--board", board,
                   env=viewer_env) as (proc, _):
        run = NoteEdits("text", receipt, Window(box, display, proc), endpoint, board,
                        lambda: [p for _, kind, p in wire.records() if kind == "request"])
        current = run.snapshot()
        opening = current["opening"]
        rows = {row["id"]: row for row in current["objects"]}
        # The clipboard's owners live as long as the text board's viewer.
        clipboard = SimpleNamespace(box=box, name="text", stack=stack, env=env)

        def stalled_paste(name, text):
            """`xclip` owning the clipboard with `text`, stopped, and a function that lets it go on and waits until it
            has answered the pastes asked of it, then for them to land."""
            owner, resume = clipboard_owner(clipboard, text, name)
            os.kill(owner.pid, signal.SIGSTOP)

            def answered():
                # A paste that typing replaced while it waited lets its read go, and xclip, answering into the window
                # that read had, takes it for an error and exits: no paste waits for it then.
                if owner.poll() is not None:
                    return
                try:
                    held = box.run("xclip", "-o", "-selection", "clipboard", env=env).stdout
                except subprocess.TimeoutExpired:
                    held = None
                require(held == text.encode(), "not yet")

            def landed():
                resume()
                until(f"{name}: xclip answers the paste", run.proc, answered)
                time.sleep(0.4)

            return landed

        def clipboard_holds(label, text):
            def probe():
                held = box.run("xclip", "-o", "-selection", "clipboard", env=env).stdout
                require(held == text.encode(), f"{label}: the clipboard holds {held[:80]!r}")

            until(label, run.proc, probe)
            run.checkpoint(label, characters=len(text))

        def keyboard(*layout):
            """Lay the keyboard out as `layout` says, for the viewer, which reads the new layout before the next key."""
            result = box.run("setxkbmap", *layout, env=env)
            require(result.returncode == 0, f"setxkbmap failed: {result.stderr.decode(errors='replace')}")
            time.sleep(SETTLE_S)

        def inspector_footer(label, check):
            """The inspector's footer label once `check` holds of its width."""
            widths = []

            def probe(image):
                width = inspector_label_width(run.window, image)
                require(check(width), f"the inspector's footer label is {width} px wide")
                widths.append(width)
                return dict(footer_label_px=width)

            frame(run.window, run.receipt, f"notes-text-{label}", probe, run.started)
            return widths[-1]

        def lit(label, base=None, over=None):
            """How many pixels of the open editor are the color of selected text: at least 40 more than `base`, if
            given, once a selection is lit; at least 40 fewer than `over`, if given, once what was lit is not."""
            seen = []

            def check(image):
                require(scrimmed(run.window, image), "the editor is not open")
                count = sum(n for n, color in image.getcolors(1 << 24)
                            if all(abs(a - b) <= 3 for a, b in zip(color, SELECTED_TEXT)))
                require(base is None or count >= base + 40, f"{count} pixels lit as selected text, {base} before")
                require(over is None or count + 40 <= over, f"{count} pixels lit as selected text, {over} before")
                seen.append(count)
                return dict(lit=count)

            frame(run.window, run.receipt, f"notes-text-{label}", check, run.started)
            return seen[-1]

        run.look("01-fit", TEXT_NOTE_FRAME, selected=False)
        # Before any Copy or Cut: the viewer holds no clipboard yet.
        calm = run.detail["perf"]["calm_idle"] = idle(run.proc.pid)
        run.mouse(run.point(TEXT_NOTE_FRAME, 60, 70), "click", 1)
        run.look("02-note-selected", TEXT_NOTE_FRAME)
        # Up keeps the column, Ctrl+Left goes to the start of a word, Home to the start of the line, Shift selects,
        # what is typed replaces the selection, Delete takes the character after the caret, and Ctrl+Backspace the word
        # before it.
        run.act("key", "e")
        unlit = lit("03-note-editor")
        run.act("key", "--delay", 20, "Up", "ctrl+Left")
        run.typed("big ")
        run.act("key", "--delay", 20, "Home", *["shift+Right"] * 5)
        lit("04-five-characters-selected", unlit)
        run.typed("x")
        run.act("key", "--delay", 20, "Delete", "Down", "End", "ctrl+BackSpace")
        run.unchanged("editing in the middle of the text", current)
        # Ctrl+A and Ctrl+C copy the whole text, Ctrl+X cuts the last word, and Ctrl+V brings it back at the start,
        # before what is typed after it.
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("copy the whole text", "xbig gamma\nsecond ")
        run.act("key", "--delay", 20, "ctrl+End", "ctrl+shift+Left", "ctrl+x")
        clipboard_holds("cut the last word", "second ")
        run.act("key", "--delay", 20, "ctrl+Home", "ctrl+v")
        run.typed("ok ")
        run.act("key", "--delay", 20, "Tab", "shift+Home")
        run.typed("Edited")
        run.editor("05-note-edited")
        run.unchanged("copy, cut and paste", current)
        edited = dict(title="Edited", markdown="second ok xbig gamma\n")
        note = run.save("save the edited note", rows[TEXT_NOTE], opening, **edited)
        run.undo("undo the edited note", "ctrl+z", "undo", note,
                 lambda: run.holds("undo the edited note", TEXT_NOTE, title="Caret", markdown=TEXT_NOTE_TEXT))
        run.undo("redo the edited note", "ctrl+shift+z", "redo", note,
                 lambda: run.holds("redo the edited note", TEXT_NOTE, **edited))

        # `e` on a group renames it: Enter saves, and writes nothing while the title is as it was.
        run.mouse(run.point(TEXT_GROUP_FRAME, 20, 10), "click", 1)
        before = run.snapshot()
        run.act("key", "e")
        run.editor("06-rename-group")
        run.act("key", "Return")
        run.unchanged("enter on an unchanged title", before)
        run.act("key", "e")
        unlit = lit("07-rename-group-again")
        run.act("key", "shift+Home")
        lit("08-group-title-selected", unlit)
        run.typed("Crew")
        rename = run.save("rename the group", rows[TEXT_GROUP], opening, keys=("Return",), title="Crew")
        run.undo("undo the rename", "ctrl+z", "undo", rename,
                 lambda: run.holds("undo the rename", TEXT_GROUP, title="Team"))
        run.undo("redo the rename", "ctrl+y", "redo", rename,
                 lambda: run.holds("redo the rename", TEXT_GROUP, title="Crew"))
        # Two pastes of two lines over all of the title, asked for while the clipboard's owner has stopped, each land
        # only the first line, and Enter saves just that.
        landed = stalled_paste("two-lines", TEXT_TWO_LINES)
        run.act("key", "e")
        run.editor("08a-rename-group-by-paste")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v", "ctrl+v")
        landed()
        pasted = run.save("rename the group by pasting two lines", run.note(TEXT_GROUP), opening, keys=("Return",),
                          title="firstfirst")
        run.undo("undo the pasted rename", "ctrl+z", "undo", pasted,
                 lambda: run.holds("undo the pasted rename", TEXT_GROUP, title="Crew"))
        # A paste far past what a note holds, `short` and a line of 1 MiB, brings the title the start of its first line,
        # as a field of one line takes it, though the read keeps no more than that of it.
        landed = stalled_paste("huge-two-lines", TEXT_HUGE_TWO_LINES)
        run.act("key", "e")
        run.editor("08b-rename-group-by-huge-paste")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
        landed()
        huge = run.save("rename the group by pasting past what a note holds", run.note(TEXT_GROUP), opening,
                        keys=("Return",), title="short")
        run.undo("undo the huge pasted rename", "ctrl+z", "undo", huge,
                 lambda: run.holds("undo the huge pasted rename", TEXT_GROUP, title="Crew"))
        # As the review found it: a paste of 1,023 `a`s, a CRLF, and a second line past 1 MiB brought the title a
        # 1,024th byte, the `\r`, as the read kept too little of the paste to see the `\n` after it. The title takes the
        # 1,023 `a`s alone.
        landed = stalled_paste("crlf-title", TEXT_CRLF_TITLE_PASTE)
        run.act("key", "e")
        run.editor("08b2-rename-group-by-crlf-paste")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
        landed()
        crlf_title = run.save("rename the group by pasting 1,023 a and a crlf", run.note(TEXT_GROUP), opening,
                              keys=("Return",), title="a" * 1023)
        run.undo("undo the crlf pasted rename", "ctrl+z", "undo", crlf_title,
                 lambda: run.holds("undo the crlf pasted rename", TEXT_GROUP, title="Crew"))
        # As the review of r12 found it: a title of 60 `क`, the caret at its end, then Left 48 times, to the first
        # character that the field shows, after its `…`, and `ा` (U+093E), a vowel sign that joins the `क` before it
        # into one character, `का`. The field went on showing from where it had, now inside `का`: its left edge showed
        # the sign on its own, which the font draws on a dotted circle. The field shows from the start of a character:
        # it shows the title just as Left and Right show the same title, `का` and all, at the same caret, from the left
        # edge; so does `ख` typed there in place of the sign, which joins nothing; and Enter saves all 183 bytes of the
        # title.
        def group_title(label, title, *keys):
            """The editor of the group's title, opened anew, once `title`, pasted over all of it, and `keys` show."""
            clipboard_owner(clipboard, title, label)
            run.act("key", "e")
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
            time.sleep(0.6)
            run.act("key", "--delay", 20, *keys)
            time.sleep(SETTLE_S)

            def check(image):
                require(scrimmed(run.window, image), "the editor is not open")
                return dict(editor=True)

            return frame(run.window, run.receipt, f"notes-text-{label}", check, run.started)

        def apart(a, b, box):
            """How many pixels in `box` differ by more than 32 in a channel between images `a` and `b`."""
            red, green, blue = ImageChops.difference(a.crop(box), b.crop(box)).split()
            most = ImageChops.lighter(ImageChops.lighter(red, green), blue)
            return most.point(lambda value: 255 if value > 32 else 0).histogram()[255]

        ka, kha, aa = "\u0915", "\u0916", "\u093e"
        shown = {}
        # The field shows 48 characters, code points as it counts them: Left 48 times from the end of 60 `क` reaches the
        # first that it shows. Right from Home, to 48 code points past the start of `का`, or of `ख`, has the field show
        # from that start on, and Left takes the caret back to just after it.
        for name, title, right, left in (("ka-aa", ka * 12 + aa + ka * 48, 58, 46),
                                         ("kha", ka * 12 + kha + ka * 48, 60, 47)):
            shown[name] = group_title(f"08b3-{name}-at-the-left-edge-by-left-and-right", title, "Home",
                                      *["Right"] * right, *["Left"] * left)
            run.act("key", "Escape")
        for name, key in (("kha", "U0916"), ("ka-aa", "U093E")):
            shown[f"typed-{name}"] = group_title(f"08b3-{name}-typed-at-the-left-edge", ka * 60, "End",
                                                 *["Left"] * 48, key)
            if name == "kha":
                run.act("key", "Escape")
        run.unchanged("titles shown but for the last are not saved")
        # The title's row from where the two titles shown by Left and Right part, at their first character.
        parted = ImageChops.difference(shown["ka-aa"], shown["kha"]).getbbox()
        require(parted is not None, "titles with ka-aa and kha at the field's left edge look the same")
        row = (parted[0] - 2, parted[1] - 2, parted[2] + 2, parted[3] + 2)
        seen = dict(row=row, ka_aa_from_kha=apart(shown["ka-aa"], shown["kha"], row),
                    typed_ka_aa=apart(shown["typed-ka-aa"], shown["ka-aa"], row),
                    typed_kha=apart(shown["typed-kha"], shown["kha"], row))
        run.checkpoint("the title field shows whole characters from its left edge", **seen)
        require(seen["ka_aa_from_kha"] >= 40 and not seen["typed_ka_aa"] and not seen["typed_kha"],
                f"the title field, by how many pixels apart: {seen}")
        title = ka * 12 + aa + ka * 48
        signed = run.save("rename the group with a vowel sign typed at the field's left edge", run.note(TEXT_GROUP),
                          opening, keys=("Return",), title=title)
        require(len(title.encode()) == 183, "the title is not 183 bytes")
        run.undo("undo the rename with a vowel sign", "ctrl+z", "undo", signed,
                 lambda: run.holds("undo the rename with a vowel sign", TEXT_GROUP, title="Crew"))

        # As the review found it: a title of `言葉` 30 times, a paste of `!` that waits at its start, then Ctrl+A, which
        # shows the title's end, before `!` lands. A scroll before the title was whole again split `葉`, and the viewer
        # ended; now it goes on, the selection holding `!` too, which Ctrl+C copies with the rest. Esc writes nothing.
        multibyte = "言葉" * 30
        clipboard_owner(clipboard, multibyte, "multibyte-title")
        run.act("key", "e")
        run.editor("08c-multibyte-title")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
        time.sleep(0.6)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("a title of 30 times 言葉 by paste", multibyte)
        landed = stalled_paste("multibyte-bang", "!")
        run.act("key", "--delay", 20, "Home", "ctrl+v", "ctrl+a")
        landed()
        require(run.proc.poll() is None, f"the viewer ended with {run.proc.poll()} as `!` landed under the selection")
        run.act("key", "ctrl+c")
        clipboard_holds("a paste that lands under a selection of all of a multibyte title splits nothing", "!" + multibyte)
        run.act("key", "Escape")
        run.unchanged("the multibyte title is not saved")
        # As the review found it: a new note's empty title, a paste of `P` that waits, then Ctrl+A and Ctrl+V, which
        # brought `PP`. All of the title, chosen as such, holds what the first paste brings, which the second replaces:
        # `P`, then `!` typed after it.
        landed = stalled_paste("empty-title", "P")
        run.act("key", "ctrl+shift+n")
        run.editor("08d-empty-title")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+a", "ctrl+v")
        landed()
        run.act("key", "End")
        run.typed("!")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("select all of an empty title holds what a waiting paste brings", "P!")
        run.act("key", "Escape")
        run.unchanged("the new note is not saved")

        # `e` on a rectangle and on a text shape edits its text, over lines of its own.
        run.mouse(run.point(TEXT_BOX_FRAME, 100, 50), "click", 1)
        run.act("key", "e")
        unlit = lit("09-box-text")
        run.act("key", "--delay", 20, "ctrl+Left", "ctrl+shift+Right")
        lit("10-box-word-selected", unlit)
        run.typed("text")
        run.act("key", "Return")
        run.typed("two")
        boxed = run.save("save the box's text", rows[TEXT_BOX], opening, text="Box text\ntwo")
        run.undo("undo the box's text", "ctrl+z", "undo", boxed,
                 lambda: run.holds("undo the box's text", TEXT_BOX, text="Box label"))
        run.undo("redo the box's text", "ctrl+shift+z", "redo", boxed,
                 lambda: run.holds("redo the box's text", TEXT_BOX, text="Box text\ntwo"))
        run.mouse(run.point(TEXT_PLAIN_FRAME, 100, 30), "click", 1)
        run.act("key", "e")
        run.editor("11-plain-text")
        run.act("key", "ctrl+Home")
        run.typed("My ")
        plain = run.save("save the text shape", rows[TEXT_PLAIN], opening, text="My Plain text")
        run.undo("undo the text shape", "ctrl+z", "undo", plain,
                 lambda: run.holds("undo the text shape", TEXT_PLAIN, text="Plain text"))
        run.undo("redo the text shape", "ctrl+shift+z", "redo", plain,
                 lambda: run.holds("redo the text shape", TEXT_PLAIN, text="My Plain text"))
        # As the review found it: `e` on a shape of a kind the wire does not name, a diamond, which the viewer draws as
        # a rectangle, opened the editor on its text, and a save wrote what was typed. `e` opens nothing, and nothing
        # the keys do after it writes.
        before = run.snapshot()
        run.mouse(run.point(TEXT_DIAMOND_FRAME, 60, 30), "click", 1)
        run.look("11a-diamond-selected", TEXT_DIAMOND_FRAME)
        run.act("key", "e")
        time.sleep(SETTLE_S)
        run.look("11b-e-on-a-diamond-opens-no-editor", TEXT_DIAMOND_FRAME)
        run.typed("new")
        run.act("key", "--delay", 20, "ctrl+Return", "Escape", "Escape")
        run.unchanged("e on a diamond edits nothing", before)

        # `one\r\ntwo`: End on its first line stops before the line break, so `!` goes at that line's end; `!` typed
        # over the selected `!` goes past it, with `?` after it; and in the title, `!` typed at the start of `am`, which
        # a stalled paste waits to replace, stays before what the paste brings.
        run.mouse(run.point(TEXT_CRLF_FRAME, 80, 70), "click", 1)
        run.act("key", "e")
        unlit = lit("12-crlf-note")
        # In the title, a dead key composes its accent over `am`, selected: what is composed shows in place of `am`, so
        # nothing shows lit while it does. The window loses the keyboard, and X11 deletes what was composed: `am` stays,
        # lit again, for Ctrl+C to copy once the keyboard is back.
        root = re.search(rb"Window id: (0x[0-9a-f]+)", box.run("xwininfo", "-root", env=env).stdout)[1].decode()
        run.act("key", "--delay", 20, "Tab", "shift+Left", "shift+Left")
        selected = lit("12a-am-selected", unlit)
        keyboard("-layout", "us", "-variant", "intl")
        run.act("key", "dead_acute")
        lit("12a-dead-key-composes-over-am", over=selected)
        run.act("windowfocus", "--sync", root)
        time.sleep(SETTLE_S)
        run.act("windowfocus", "--sync", run.window.id)
        keyboard("-layout", "us")
        lit("12a-composition-cancelled-am-lit-again", unlit)
        run.act("key", "ctrl+c")
        clipboard_holds("a composition cancelled as the keyboard leaves keeps its selection", "am")
        # `m` selected, a dead key, which composes over it, then Ctrl+X: X11 commits the accent as the chord's key comes,
        # before that key reaches the editor, which ends the composition instead, so Ctrl+X cuts `m`, not the accent
        # typed over it. Ctrl+V puts `m` back, and the title is `Team` again, with no accent.
        keyboard("-layout", "us", "-variant", "intl")
        run.act("key", "--delay", 20, "End", "shift+Left")
        selected = lit("12b-m-selected", unlit)
        run.act("key", "dead_acute")
        lit("12b-dead-key-composes-over-m", over=selected)
        run.act("key", "ctrl+x")
        keyboard("-layout", "us")
        clipboard_holds("ctrl+x after a dead key cuts what is selected", "m")
        run.act("key", "ctrl+v")
        time.sleep(SETTLE_S)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("the cut m pasted back leaves the title with no accent", "Team")
        run.act("key", "--delay", 20, "Tab", "ctrl+Home", "End")
        run.typed("!")
        run.act("key", "shift+Left")
        run.typed("!?")
        run.act("key", "--delay", 20, "Tab", "End", "shift+Left", "shift+Left")
        landed = stalled_paste("late-x", "X")
        run.act("key", "--delay", 20, "ctrl+v", "Left")
        run.typed("!")
        run.editor("13-crlf-note-paste-waits")
        landed()
        crlf = run.save("save the crlf note", rows[TEXT_CRLF], opening, title="Te!X", markdown="one!?\r\ntwo")
        run.undo("undo the crlf note", "ctrl+z", "undo", crlf,
                 lambda: run.holds("undo the crlf note", TEXT_CRLF, title="Team", markdown=TEXT_CRLF_TEXT))

        # `one\rX\ntwo`: `X` cut while the read back that would confirm the write cannot set up its connection before the
        # 2 s that a write has run out. The clipboard did not take `X`, as far as the viewer hears, and it goes back
        # exactly where it was, between the `\r` and the `\n`, where the caret never stops: the note is as it was.
        run.mouse(run.point(TEXT_CR_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13a-lone-cr-note-cut")
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 20, "ctrl+Home", "End", "shift+Left", "ctrl+x")
            time.sleep(CUT_REFUSED_S)
        time.sleep(SETTLE_S)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("the refused cut of the x between a cr and its lf comes back between them", TEXT_CR_TEXT)
        run.act("key", "Escape")
        run.unchanged("the note that the refused cut of x came back to is as it was")
        # As the review found it: `one\rX\ntwo` cut, which the clipboard takes, and pasted back lost its `\r`, as a paste
        # took every `\r` out. A paste makes only `\r\n` the note's `\n`: the `\r` on its own comes back too, in each of
        # two pastes of it, which Ctrl+C copies whole.
        run.mouse(run.point(TEXT_CR_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13a-lone-cr-note-round-trip")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+x")
        clipboard_holds("the cut of one\\rX\\ntwo reaches the clipboard whole", TEXT_CR_TEXT)
        time.sleep(SETTLE_S)
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+v")
        time.sleep(0.6)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("the cut text pasted back keeps its lone cr", TEXT_CR_TEXT * 2)
        run.act("key", "Escape")
        run.unchanged("the note whose text was cut and pasted back twice is not saved")
        # A paste of `x\ry\r\n` over and over, past 1 MiB as `xclip` hands it over, INCR, a piece at a time, and read in
        # pages of 256 KiB: one page ends between a `\r` and its `\n`, another on a `\r` on its own. Each `\r\n` is the
        # note's `\n` and it fits; each `\r` on its own stays, which Ctrl+C copies whole.
        paged = 262_000
        clipboard_owner(clipboard, "x\ry\r\n" * paged, "paged-cr")
        run.mouse(run.point(TEXT_CR_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13a-lone-cr-note-paged-paste")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
        time.sleep(2)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("a paged paste makes each cr lf one lf and keeps each lone cr", "x\ry\n" * paged)
        run.act("key", "Escape")
        run.unchanged("the note that the paged paste landed in is not saved")
        # Ctrl+V after the `X`, while the clipboard's owner has stopped, then Backspace, which, while the paste waits,
        # takes the `X` and puts the `\r` and the `\n` together. Keys act as if the paste had landed when Ctrl+V was
        # pressed: once it lands, Backspace takes its `P`, and the `X` is back between the `\r` and the `\n`, so the
        # note is as it was and Save writes nothing.
        run.mouse(run.point(TEXT_CR_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13a-lone-cr-note")
        landed = stalled_paste("lone-cr", "P")
        run.act("key", "--delay", 20, "ctrl+Home", "End", "ctrl+v", "BackSpace")
        landed()
        run.act("key", "ctrl+Return")
        run.unchanged("backspace after a waiting paste takes what it brings, leaving the lone cr note as it was")

        # `abc`: `b` cut, then `ac`, while the read back that would confirm each write cannot set up its connection in
        # time. The clipboard takes neither, and `abc` comes back, `b` in its place in the text of `ac`.
        run.mouse(run.point(TEXT_CUTS_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13b-cuts-note-b-then-ac")
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 40, "ctrl+End", "Left", "shift+Left", "ctrl+x", "ctrl+a", "ctrl+x")
            time.sleep(CUT_REFUSED_S)
        time.sleep(SETTLE_S)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("refused cuts of b, then of ac, bring abc back", "abc")
        run.act("key", "Escape")
        run.unchanged("the note that the refused cuts of b and ac came back to is as it was")
        # `c` and `b` cut from the right while another client takes the clipboard back each time and never hands its
        # text over, so that the Cut of `c` waits to hear whether the clipboard took it, and that of `b` waits behind it.
        # That client goes, and `a` is cut: its write takes the place of the one of `b`, which hears at once that its
        # text never reached the clipboard and comes back. The clipboard never took `c` either, which comes back after
        # `b`, in the order of the text, once its 2 s run out, and then takes `a`.
        run.mouse(run.point(TEXT_CUTS_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13b-cuts-note")
        end_thief = clipboard_thief(clipboard, "cut-thief")
        cleared = box.scratch / f"{clipboard.name}-cut-thief.ready.cleared"
        # Held only until the thief has taken the clipboard back from the Cut of `c`, so that its read back asks the
        # thief, never the viewer itself.
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 40, "ctrl+End", "shift+Left", "ctrl+x", "shift+Left", "ctrl+x")
            time.sleep(0.3)
        time.sleep(0.2)
        # The Cut of `c` took the clipboard from the thief once; that of `b`, which waits behind it while the thief never
        # answers its read back, has not yet: a Cut's text reaches the clipboard only in its turn.
        takes = len(cleared.read_text().splitlines()) if cleared.exists() else 0
        require(takes == 1, f"the cuts of c and b took the clipboard {takes} times while the cut of c waited to hear")
        run.checkpoint("a cut waiting behind another has not reached the clipboard", taken_from_thief=takes)
        end_thief()
        run.act("key", "--delay", 40, "shift+Left", "ctrl+x")
        clipboard_holds("the last cut reaches the clipboard once the client that took it back is gone", "a")
        time.sleep(CUT_REFUSED_S)
        # Once the read back of `c` has heard nothing, `c` and `b` are back.
        time.sleep(SETTLE_S)
        run.save("save the note the refused cuts came back to", rows[TEXT_CUTS], opening, markdown="bc")
        # `bc`: Ctrl+V after `b` while the clipboard's owner has stopped, then `c` cut while another client takes the
        # clipboard back and says at once that it holds no such text, then Save, which waits for the paste. A refused
        # Cut acts as if Ctrl+X had done nothing, so `c` is back at once, before Save is pressed: once the owner goes
        # on, the paste lands and the Save that waited for it writes `bPc`.
        owner, resume = clipboard_owner(clipboard, "P", "save-waits")
        os.kill(owner.pid, signal.SIGSTOP)
        run.mouse(run.point(TEXT_CUTS_FRAME, 80, 50), "click", 1)
        run.act("key", "e")
        run.editor("13b-cuts-note-save-waits")
        run.act("key", "--delay", 20, "ctrl+End", "Left", "ctrl+v")
        end_refuser = clipboard_taker(clipboard, "save-waits-refuser", "refuse")
        # Held only until the refuser has taken the clipboard back from the Cut, so that its read back asks the refuser.
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 20, "shift+End", "ctrl+x")
            time.sleep(0.3)
        time.sleep(0.5)
        run.act("key", "ctrl+Return")
        end_refuser()
        run.unchanged("a save waits for the paste")
        cuts = run.note(TEXT_CUTS)
        # The owner answers the paste, which it was asked for before it lost the clipboard, then exits.
        resume()
        run.save("the save that waited for the paste after a refused cut writes it", cuts, opening, keys=(),
                 markdown="bPc")
        time.sleep(0.6)
        run.unchanged("one save of the paste after a refused cut")

        # As the review found it: in an empty note, a paste while the clipboard's owner, which holds `OLD`, has
        # stopped, then Ctrl+A and `X`, which leave that paste nothing to change; another owner, which answers, then
        # takes the clipboard with `NEW`. A paste of it, and Save, waited for the read of the stopped owner that the
        # paste `X` replaced still held, and once that owner went on saved `XOLD`; and with five such pastes, past four
        # that wait (r10), it still did. Those pastes stop waiting at once, however many: the next reads the clipboard
        # anew, Save writes `XNEW` well inside the 4 s that the stopped owner's read may take, and that owner's answer,
        # once it goes on, writes nothing. The new owner is known to hold the clipboard without a read that may reach
        # the stopped one: as a review of r11 found, a timer started only after such a read, which waited out those
        # 4 s, passed the broken build. And as a review of r12 found, so did a timer started from Ctrl+A, once the
        # driver was held up past those 4 s between the pastes and Ctrl+A: the pastes had given up by then, and the
        # read of `NEW` waited for nothing. The time runs from just before the first paste, a read of the stopped owner
        # must still be in flight as Ctrl+A goes over the pastes, and all of it, to the host holding `XNEW`, must end
        # inside PROMPT_PASTE_S.
        old_owner, resume_old = clipboard_owner(clipboard, "OLD", "superseded-old")
        os.kill(old_owner.pid, signal.SIGSTOP)
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b2-paste-that-typing-replaced")

        def still_reading(label, asked, threads):
            """Wait within the paste deadline for a new data worker, not just an owner lookup."""
            until(label, run.proc, lambda: require_paste_reader(run.proc.pid, threads),
                  timeout=max(0.02, asked + PROMPT_PASTE_S - time.monotonic()), interval=0.02)

        def saved():
            require(len(run.writes()) > run.count, "not yet")

        threads = paste_readers(run.proc.pid)
        asked = time.monotonic()
        run.act("key", "--delay", 20, *["ctrl+v"] * 5)
        still_reading("a read waits for the stopped owner of OLD as ctrl+a goes over the five pastes", asked, threads)
        run.act("key", "ctrl+a")
        run.typed("X")
        clipboard_owner(clipboard, "NEW", "superseded-new")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+Return")
        try:
            until("save after a paste of NEW", run.proc, saved,
                  timeout=max(0.02, asked + PROMPT_PASTE_S - time.monotonic()), interval=0.02)
        except AssertionError:
            # What the viewer writes once the stopped owner goes on, as the review saw it.
            resume_old()
            time.sleep(1)
            late = [request["params"].get("props") for request in run.writes()[run.count:]]
            raise AssertionError(f"a paste of NEW and Save wrote nothing within {PROMPT_PASTE_S} s of the first of the "
                                 f"pastes that waited for the stopped owner of OLD; once it went on, the viewer wrote "
                                 f"{late}")
        run.save("a paste after one that typing replaced saves xnew", rows[TEXT_SWAP], opening, keys=(),
                 markdown="XNEW")
        save_ms = elapsed(asked)
        require(save_ms <= PROMPT_PASTE_S * 1000,
                f"the host held XNEW {save_ms} ms from the first of the pastes that waited for the stopped owner of "
                f"OLD, past {PROMPT_PASTE_S} s")
        resume_old()
        until("the owner of OLD goes on, answers and exits", run.proc,
              lambda: require(old_owner.poll() is not None, "not yet"), timeout=4)
        time.sleep(SETTLE_S)
        run.unchanged("the late answer of OLD writes nothing")
        run.holds("the note keeps xnew once the owner of OLD answered", TEXT_SWAP, markdown="XNEW")
        run.checkpoint("a paste that typing replaced holds up no later paste", save_ms=save_ms)
        # As the review found it: `A`, a paste at its start while the clipboard's owner has stopped, Ctrl+A, another
        # paste, Left and `!`, then both pastes answer `P`: the first came back once `!` parted it from the second, and
        # Save wrote `P!P`. Had the first landed at once, the second would replace all of `PA`, with `!` typed before
        # it: `!P`.
        landed = stalled_paste("replaced-by-a-paste", "P")
        run.mouse(run.point(TEXT_BANG_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b3-paste-that-a-paste-replaced")
        run.act("key", "--delay", 20, "Home", "ctrl+v", "ctrl+a", "ctrl+v", "Left")
        run.typed("!")
        landed()
        run.save("a paste that a later paste replaced stays replaced", rows[TEXT_BANG], opening, markdown="!P")
        # As the review found it: Ctrl+Shift+X cut `keep`, as Ctrl+X does, and Save wrote an empty note. It is no chord
        # of the field: the clipboard keeps what another client put there, and the note keeps `keep`, which Save
        # leaves as it was.
        clipboard_owner(clipboard, "not keep", "shift-x")
        run.mouse(run.point(TEXT_KEEP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b4-ctrl-shift-x")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+shift+x")
        time.sleep(2 * SETTLE_S)
        held = box.run("xclip", "-o", "-selection", "clipboard", env=env).stdout
        require(held == b"not keep", f"ctrl+shift+x over keep put {held!r} on the clipboard")
        run.act("key", "ctrl+Return")
        run.unchanged("ctrl+shift+x leaves keep in the note, which save writes nothing over")
        run.checkpoint("ctrl+shift+x cuts nothing", clipboard=held.decode())

        def pasted(label):
            """Waits until the reads of the clipboard for the pastes asked for so far have ended, and they landed."""
            time.sleep(SETTLE_S)
            until(label, run.proc, lambda: require(not paste_readers(run.proc.pid), "not yet"))
            time.sleep(SETTLE_S)

        # As the review of r10 found it: in an empty note, a paste of `AB` while the clipboard's owner has stopped, then
        # Home, Ctrl+Shift+Home, Delete and `!`. Had `AB` landed at once, Home would go to its start and Delete take
        # `A`: `!B`. The paste stopped waiting as though nothing it brought could change the note, and Save wrote `!`.
        # It waits until a step leaves the note the same whatever it brings: Save writes `!B`.
        landed = stalled_paste("home-delete", "AB")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b5-paste-under-home-and-delete")
        run.act("key", "--delay", 20, "ctrl+a", "Delete", "ctrl+v", "Home", "ctrl+shift+Home", "Delete")
        run.typed("!")
        landed()
        run.save("a waiting paste stays under home and delete", run.note(TEXT_SWAP), opening, markdown="!B")
        # As the review of r10 found it: in an empty note, a paste of `AB` while the owner has stopped, Save, then
        # Backspace, which shows nothing to erase while the paste waits. Once `AB` landed, the Save that waited wrote
        # `A`, which no Save was pressed for. An erase while a paste waits takes that Save back: nothing is written once
        # the paste lands, and the next Save writes `A`.
        landed = stalled_paste("save-then-backspace", "AB")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b6-save-then-backspace")
        run.act("key", "--delay", 20, "ctrl+a", "Delete", "ctrl+v", "ctrl+Return", "BackSpace")
        landed()
        run.unchanged("backspace while a paste waits takes back the save that waited for it")
        run.save("save after backspace writes what the paste left", run.note(TEXT_SWAP), opening, markdown="A")
        # As the review of r10 found it: Backspace after `e` and a combining acute, which show as one `é`, left a bare
        # `e`. Keys step over and erase what shows as one character whole: `é!é` pasted at the end of `keep`, then
        # Backspace takes the last `é`, Left steps over `!`, and over the first `é`, which Delete takes: `keep!`.
        clipboard_owner(clipboard, "e\u0301!e\u0301", "graphemes")
        run.mouse(run.point(TEXT_KEEP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b7-graphemes")
        run.act("key", "--delay", 20, "ctrl+End", "ctrl+v")
        pasted("the paste of e, a combining acute, ! and the same again lands")
        run.act("key", "--delay", 20, "BackSpace", "Left", "Left", "Delete")
        run.save("keys step over and erase e and its combining acute whole", run.note(TEXT_KEEP), opening,
                 markdown="keep!")
        # As the review of r10 found it: in a note of 900 KiB, four pastes while the clipboard's owner has stopped, then
        # Ctrl+A and `!`, held the window's thread 85 ms and more, as each paste was tried against what the others might
        # bring, with the text copied each time. Typing over all of the text leaves the note the same however they come
        # out, which the editor knows at once: the window's thread takes well under NOTES_UI_MS, the pastes stop waiting
        # and their read stops, and Save writes `!`.
        clipboard_owner(clipboard, TEXT_900_KIB, "900-kib")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b8-900-kib")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v")
        pasted("900 KiB lands in the note")
        landed = stalled_paste("900-kib-stalled", "P")
        run.act("key", "--delay", 20, *["Left", "ctrl+v"] * 4)
        time.sleep(SETTLE_S)
        require(paste_readers(run.proc.pid), "no read waits for the stopped owner for the four pastes")
        label = "ctrl+a and ! in 900 KiB while four pastes wait"
        before = ui_cpu_ms(run.proc.pid)
        run.act("key", "ctrl+a")
        run.typed("!")
        time.sleep(SETTLE_S)
        spent = run.detail["perf"]["ui_ms"][label] = round(ui_cpu_ms(run.proc.pid) - before, 1)
        require(spent < NOTES_UI_MS, f"{label} used {spent} ms of viewer UI CPU")
        until("the read for the four pastes stops", run.proc,
              lambda: require(not paste_readers(run.proc.pid), "not yet"), timeout=2)
        landed()
        run.save("typing over 900 KiB while four pastes wait saves !", run.note(TEXT_SWAP), opening, markdown="!")
        run.checkpoint("typing over 900 KiB lets four waiting pastes go", ui_ms=spent, characters=len(TEXT_900_KIB))
        # As the review of r11 found it: `keep`, a paste at its end while the clipboard's owner has stopped, Save, then
        # Ctrl+Home, Right, Left and Backspace, which is at the start of the note however the paste comes out. The
        # Backspace took back the Save, which the paste landing never sent. An erase while a Save waits leaves it to the
        # answers to say whether it erased anything: this one erased nothing, so the Save that waited writes `keepP` once
        # the paste lands, without another Save.
        landed = stalled_paste("backspace-at-start", "P")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b9-backspace-at-the-start")
        run.act("key", "--delay", 20, "ctrl+a", "Delete")
        run.typed("keep")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+Return", "ctrl+Home", "Right", "Left", "BackSpace")
        run.unchanged("a save waits for the paste under a backspace at the start")
        note = run.note(TEXT_SWAP)
        landed()
        run.save("a backspace at the start leaves the save that waited for the paste to write keepP", note, opening,
                 keys=(), markdown="keepP")
        # As the review of r11 found it: a note full to the byte, its first byte selected, a paste of `XX` over it while
        # the clipboard's owner has stopped, Ctrl+Shift+End, which selects all of the note only because that paste has
        # no room, another paste of `XX`, and Save. Once the owner went on, the Save wrote `XX` over the whole note. The
        # second paste went over all of it only because the first had no room, which the editor says, so the Save that
        # waited writes nothing.
        landed = stalled_paste("brim", "XX")
        reads = sum(request["method"] == "object.get" for request in run.requests())
        run.mouse(run.point(TEXT_BRIM_FRAME, 50, 30), "click", 1)
        run.act("key", "e")
        until("the editor reads the full note whole", run.proc, lambda: require(
            sum(request["method"] == "object.get" for request in run.requests()) > reads, "not yet"))
        time.sleep(1)
        run.editor("13b10-full-note-two-pastes")
        run.act("key", "--delay", 20, "ctrl+Home", "shift+Right", "ctrl+v", "ctrl+shift+End", "ctrl+v",
                "ctrl+Return")
        landed()
        time.sleep(1)
        run.unchanged("a save after a paste over all of the note that only the first paste's refusal made sends nothing")
        run.whole("the full note keeps its text", TEXT_BRIM, TEXT_BRIM_TEXT)
        run.act("key", "Escape")
        time.sleep(SETTLE_S)
        # As the review of r11 found it: an empty note, a paste while the clipboard's owner, which holds `OLD`, has
        # stopped, `-`, then another owner takes the clipboard with `NEW`, a paste of it, and Save. The second paste
        # shared the first's read of the stopped owner, and once that went on, Save wrote `OLD-OLD`. A paste shares no
        # read of another owner: the second reads `NEW` from its owner, and once the first owner goes on, the Save that
        # waited writes `OLD-NEW`.
        old_owner, resume_old = clipboard_owner(clipboard, "OLD", "owner-change-old")
        os.kill(old_owner.pid, signal.SIGSTOP)
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b11-pastes-from-two-owners")
        run.act("key", "--delay", 20, "ctrl+a", "Delete", "ctrl+v")
        run.typed("-")
        clipboard_owner(clipboard, "NEW", "owner-change-new")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+Return")
        run.unchanged("a save waits for the paste from the stopped owner")
        note = run.note(TEXT_SWAP)
        resume_old()
        run.save("pastes from two owners save old-new", note, opening, keys=(), markdown="OLD-NEW")
        # As the review of r11 found it: `draft`, five pastes at its end while the clipboard's owner, which holds `OLD`,
        # has stopped, then Shift+Left and Backspace, which leave the caret at the end however the pastes come out, and
        # Ctrl+Shift+Home and `X`, which go over all of the note. The five still waited, and once the first owner went
        # on, a paste of `NEW` from the next owner and Save saved `XOLD`. They stop waiting at `X`: Save writes `XNEW`
        # well inside the 4 s that the stopped owner's read may take, and that owner's answer writes nothing. As with
        # the five pastes above, which a review of r12 found the same of, the time runs from just before the first
        # paste, a read of the stopped owner must still be in flight as `X` goes over them, and all of it, to the host
        # holding `XNEW`, must end inside PROMPT_PASTE_S.
        old_owner, resume_old = clipboard_owner(clipboard, "OLD", "erased-suffix-old")
        os.kill(old_owner.pid, signal.SIGSTOP)
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b12-erased-suffix-then-over-all")
        run.act("key", "--delay", 20, "ctrl+a", "Delete")
        run.typed("draft")
        threads = paste_readers(run.proc.pid)
        asked = time.monotonic()
        run.act("key", "--delay", 20, *["ctrl+v"] * 5, "shift+Left", "BackSpace", "ctrl+shift+Home")
        still_reading("a read waits for the stopped owner of OLD as x goes over the five pastes", asked, threads)
        run.typed("X")
        clipboard_owner(clipboard, "NEW", "erased-suffix-new")
        note = run.note(TEXT_SWAP)
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+Return")
        try:
            until("save after x over an erased suffix", run.proc, saved,
                  timeout=max(0.02, asked + PROMPT_PASTE_S - time.monotonic()), interval=0.02)
        except AssertionError:
            resume_old()
            time.sleep(1)
            late = [request["params"].get("props") for request in run.writes()[run.count:]]
            raise AssertionError(f"a paste of NEW and Save wrote nothing within {PROMPT_PASTE_S} s of the first of the "
                                 f"pastes that X went over after an erased suffix; once the owner of OLD went on, the "
                                 f"viewer wrote {late}")
        run.save("x over all after an erased suffix saves xnew", note, opening, keys=(), markdown="XNEW")
        suffix_ms = elapsed(asked)
        require(suffix_ms <= PROMPT_PASTE_S * 1000,
                f"the host held XNEW {suffix_ms} ms from the first of the pastes that X went over after an erased "
                f"suffix, past {PROMPT_PASTE_S} s")
        resume_old()
        until("the owner of OLD goes on and exits", run.proc,
              lambda: require(old_owner.poll() is not None, "not yet"), timeout=4)
        run.unchanged("the late answer of OLD under the erased suffix writes nothing")
        run.checkpoint("an erased suffix leaves the caret at the end for x over all", save_ms=suffix_ms)
        # As the review of r11 found it: `abc`, a paste while the clipboard's owner, which holds more than a note may,
        # has stopped, then another owner, which holds `N`, stops too, and Ctrl+A, a paste of `N`, and Save. Answered
        # first, the paste too long to land took back the Save, though `N` goes over all of the note whatever it
        # brings. It is no matter in either order: the Save that waited writes `N`, once; and in the other order, with
        # `M` in place of `N`, since a Save that changes nothing writes nothing, `M`.
        for first, n in (("too-long", "N"), ("n", "M")):
            long_owner, resume_long = clipboard_owner(clipboard, TEXT_FULL_TEXT, f"under-n-{first}-long")
            os.kill(long_owner.pid, signal.SIGSTOP)
            run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
            run.act("key", "e")
            run.editor(f"13b13-too-long-under-n-{first}-first")
            run.act("key", "--delay", 20, "ctrl+a", "Delete")
            run.typed("abc")
            run.act("key", "ctrl+v")
            n_owner, resume_n = clipboard_owner(clipboard, n, f"under-n-{first}-n")
            os.kill(n_owner.pid, signal.SIGSTOP)
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+v", "ctrl+Return")
            run.unchanged(f"{first} first: a save waits for both pastes")
            require(paste_readers(run.proc.pid) == 2, f"{first} first: the pastes do not wait on a read of each owner")
            note = run.note(TEXT_SWAP)
            if first == "too-long":
                resume_long()
                until("the read of the long text ends", run.proc,
                      lambda: require(paste_readers(run.proc.pid) == 1, "not yet"), timeout=4)
                run.unchanged("the paste too long to land leaves the save waiting for n")
                resume_n()
                run.save("a save under a paste too long to land writes n", note, opening, keys=(), markdown=n)
            else:
                resume_n()
                run.save("n over all saves before the paste under it answers", note, opening, keys=(), markdown=n)
                until("the read of the long text stops", run.proc,
                      lambda: require(not paste_readers(run.proc.pid), "not yet"), timeout=PROMPT_PASTE_S)
                resume_long()
                time.sleep(1)
                run.unchanged("the late paste too long to land writes nothing")
        # As the review of r12 found it: in an empty note, a paste from an owner that has the read's request for `OLD`
        # but holds its answer back, then `-`; then the same window takes the clipboard anew, for `NEW`, which it serves
        # at once, as another client's read shows, and a paste, and Save. The second paste shared the first's read, as
        # the same window owned the clipboard, and once `OLD` came, Save wrote `OLD-OLD`. A window that takes the
        # clipboard anew is a new owner, whose text no read from before can bring: the second paste reads `NEW`, and
        # once `OLD` comes, the Save that waited writes `OLD-NEW`, once.
        end_again = clipboard_taker(clipboard, "same-window", "again", "OLD", "NEW")
        again = box.scratch / f"{clipboard.name}-same-window.ready"
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b14-the-same-window-owns-the-clipboard-anew")
        run.act("key", "--delay", 20, "ctrl+a", "Delete", "ctrl+v")
        until("the owner of OLD has the paste's request", run.proc,
              lambda: require(Path(f"{again}.asked").exists(), "not yet"))
        run.typed("-")
        Path(f"{again}.again").touch()

        def serves_new():
            held = box.run("xclip", "-o", "-selection", "clipboard", env=env).stdout
            require(held == b"NEW", f"the clipboard holds {held!r}")

        until("the same window serves NEW", run.proc, serves_new)
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+Return")
        run.unchanged("a save waits for the answer that the owner of OLD holds back")
        note = run.note(TEXT_SWAP)
        Path(f"{again}.answer").touch()
        run.save("pastes of old, then of new from the same window, save old-new", note, opening, keys=(),
                 markdown="OLD-NEW")
        time.sleep(SETTLE_S)
        run.unchanged("one save of old-new from the same window")
        end_again()
        # As the review of r12 found it: in an empty note, a paste from each of four owners in turn, `1` to `4`, each
        # stopped before its paste, so that four reads wait, with `-` typed after each; then a paste from a fifth owner,
        # which answers, of `FIFTH`, a sixth owner taking the clipboard with `SIXTH` 300 ms later, Save, and the four
        # going on. With four reads waiting, the fifth paste waited for one of them to end before it looked who owned
        # the clipboard, and so read `SIXTH`, which the clipboard held only after the paste: Save wrote
        # `1-2-3-4-SIXTH`. The fifth paste looks at once, and as it would be a fifth read, the oldest gives way, and
        # its paste brings nothing: the fifth reads `FIFTH` from its owner, no write ever holds `SIXTH`, and the Save
        # that waited writes `-2-3-4-FIFTH`.
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b15-four-waiting-owners-a-fifth-and-a-sixth")
        run.act("key", "--delay", 20, "ctrl+a", "Delete")
        since = run.count
        resumes = []
        for n in "1234":
            owner, resume = clipboard_owner(clipboard, n, f"waiting-{n}")
            os.kill(owner.pid, signal.SIGSTOP)
            resumes.append(resume)
            run.act("key", "ctrl+v")
            run.typed("-")
        until("four reads wait for the four stopped owners", run.proc,
              lambda: require(paste_readers(run.proc.pid) == 4, "not yet"), timeout=1)
        clipboard_owner(clipboard, "FIFTH", "waiting-fifth")
        run.act("key", "ctrl+v")
        time.sleep(0.3)
        clipboard_owner(clipboard, "SIXTH", "waiting-sixth")
        run.act("key", "ctrl+Return")
        note = run.note(TEXT_SWAP)
        for resume in resumes:
            resume()
        time.sleep(1)
        written = [request["params"].get("props") for request in run.writes()[since:]]
        require(not any("SIXTH" in json.dumps(props) for props in written),
                f"a paste from the fifth owner, with four reads waiting, and save wrote {written}")
        run.save("a paste past four waiting reads saves fifth, the oldest bringing nothing", note, opening, keys=(),
                 markdown="-2-3-4-FIFTH")
        time.sleep(SETTLE_S)
        run.unchanged("one save of -2-3-4-fifth")
        # As the review of r12 found it: a new note titled `T`, a paste of `AB` in its empty text while the clipboard's
        # owner has stopped, Save, Backspace, which takes the paste's `B` and so that Save back, and Save again; then
        # Ctrl+Home, Right, Left and Backspace, at the start of the text however the paste comes out, which erases
        # nothing. Once `AB` landed, that last Backspace had taken back the second Save as well, and the host had no
        # note until a third Save. An erase that erases something once the paste lands takes back the Saves before it,
        # and one that erases nothing takes back none: the second Save makes the note, with `A`, once the paste lands,
        # and nothing more is sent.
        landed = stalled_paste("saved-again", "AB")
        before = run.snapshot()
        run.act("key", "ctrl+shift+n")
        run.editor("13b16-a-new-note-saved-again-after-backspace")
        run.typed("T")
        run.act("key", "--delay", 20, "Tab", "ctrl+v", "ctrl+Return", "BackSpace", "ctrl+Return", "ctrl+Home", "Right",
                "Left", "BackSpace")
        run.unchanged("the saves of the new note wait for the paste of ab")
        landed()
        try:
            create = run.sent("object.create")["params"]
        except AssertionError as error:
            raise AssertionError(f"once the paste of AB landed, no save made the new note: {error}") from None
        made = run.arrived("the second save makes the new note", before)
        require(create["props"] == dict(title="T", markdown="A") and
                {key: made["props"].get(key) for key in ("title", "markdown")} == create["props"],
                f"the second save made {create['props']}, and the host holds {made['props']}")
        run.unchanged("the new note is made once")
        run.undo("undo the new note", "ctrl+z", "undo", create, lambda: run.gone("undo the new note", made["id"]))
        # As the review of r12 found it: `abc`, a paste of `X`, a line break and `Z` at its start while the clipboard's
        # owner has stopped, Save, then Home, Left, End, Left and Backspace. On `abc`, as the note showed while the
        # paste waited, Backspace took `b`, and that took the Save back. But with the paste in place, Home goes to the
        # start of its second line, Left to the end of its first, which End keeps, Left to the start of the note, and
        # Backspace there erases nothing, as the same keys after the paste landed show: once it lands, the Save that
        # waited writes `X\nZabc`. And `abc`, a paste of `X` at its start, Save, then Delete, which takes `a` however
        # the paste comes out: that takes the Save back, and the next Save writes `Xbc`.
        landed = stalled_paste("erases-nothing", "X\nZ")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b17-a-shown-erase-that-erases-nothing")
        run.act("key", "--delay", 20, "ctrl+a", "Delete")
        run.typed("abc")
        run.act("key", "--delay", 20, "ctrl+Home", "ctrl+v", "ctrl+Return", "Home", "Left", "End", "Left", "BackSpace")
        run.unchanged("a save waits for the paste of x, a line break and z")
        note = run.note(TEXT_SWAP)
        landed()
        try:
            run.save("backspace at the start once the paste lands leaves the save to write it", note, opening,
                     keys=(), markdown="X\nZabc")
        except AssertionError as error:
            raise AssertionError(f"once the paste of X, a line break and Z landed, the save that waited for it did not "
                                 f"write X, a line break and Zabc: {error}") from None
        time.sleep(SETTLE_S)
        run.unchanged("one save of x, a line break and zabc")
        landed = stalled_paste("erases-a", "X")
        run.mouse(run.point(TEXT_SWAP_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("13b18-delete-after-a-waiting-paste")
        run.act("key", "--delay", 20, "ctrl+a", "Delete")
        run.typed("abc")
        run.act("key", "--delay", 20, "ctrl+Home", "ctrl+v", "ctrl+Return", "Delete")
        landed()
        run.unchanged("delete after a waiting paste takes back the save that waited for it")
        run.save("save after delete writes xbc", run.note(TEXT_SWAP), opening, markdown="Xbc")

        # The inspector says Copied only once the clipboard took its text: while the read back that would confirm its
        # write cannot set up its connection in time, it says that the copy did not take, in a label wider than the one
        # that tells how to scroll; once the read back can, Copy says Copied, in a narrower one.
        run.mouse(run.point(TEXT_NOTE_FRAME, 60, 70), "click", 1)
        run.act("key", "i")
        hint = inspector_footer("13c-inspector", lambda width: width > 0)
        with read_back_waits(viewer_env):
            run.act("key", "c")
            time.sleep(CUT_REFUSED_S)
        refused = inspector_footer("13d-inspector-copy-refused", lambda width: width > hint + 40)
        run.act("key", "c")
        until("the inspector's copy reaches the clipboard", run.proc, lambda: require(
            b"second ok xbig gamma" in box.run("xclip", "-o", "-selection", "clipboard", env=env).stdout, "not yet"))
        time.sleep(SETTLE_S)
        copied = inspector_footer("13e-inspector-copied", lambda width: width < hint - 40)
        run.checkpoint("the inspector says copied only once the clipboard took it", hint_px=hint, refused_px=refused,
                       copied_px=copied)
        run.act("key", "Escape")

        # Find's query types at its caret, and Ctrl+A and Ctrl+C copy it.
        before = run.snapshot()
        run.act("key", "slash")
        run.typed("text")
        run.act("key", "Home")
        run.typed("Box ")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("copy find's query", "Box text")
        # As the review found it: the viewer's hold offered neither TIMESTAMP nor SAVE_TARGETS among its TARGETS, and
        # converted neither, and a MULTIPLE that named a target it does not offer got that target back in its pairs.
        # Another client asks for each: TARGETS names both; TIMESTAMP is an INTEGER, the time the hold took the
        # clipboard; SAVE_TARGETS, a marker, is an empty property of type NULL; and MULTIPLE hands the text over for
        # UTF8_STRING and writes None over the target it does not offer, keeping that pair's property.
        probe = box.run(sys.executable, "-c", CLIPBOARD_REQUESTOR, env=env)
        require(probe.returncode == 0, f"the clipboard requestor failed: {probe.stderr.decode(errors='replace')}")
        seen = json.loads(probe.stdout)
        offered, stamp = seen["TARGETS"], seen["TIMESTAMP"]
        require(offered is not None and offered["type"] == "ATOM" and
                {"TARGETS", "TIMESTAMP", "SAVE_TARGETS", "MULTIPLE", "UTF8_STRING"} <= set(offered["value"]),
                f"TARGETS: {offered}")
        require(stamp is not None and stamp["type"] == "INTEGER" and stamp["format"] == 32 and
                len(stamp["value"]) == 1 and stamp["value"][0] > 0, f"TIMESTAMP: {stamp}")
        require(seen["SAVE_TARGETS"] == dict(type="NULL", format=32, value=[]), f"SAVE_TARGETS: {seen['SAVE_TARGETS']}")
        pairs = ["UTF8_STRING", "EASL_PROBE_TEXT", None, "EASL_PROBE_REFUSED"]
        require(seen["MULTIPLE"] == dict(type="ATOM_PAIR", format=32, value=pairs), f"MULTIPLE: {seen['MULTIPLE']}")
        require(seen["text"] == dict(type="UTF8_STRING", format=8, value="Box text"),
                f"MULTIPLE's text: {seen['text']}")
        # As the review after found it: a read for a time before the hold took the clipboard got its text; MULTIPLE
        # with one word of pairs, which names no property, heard that it was converted; and a pair whose property the
        # server did not write kept its target. The hold refuses a read from before it held the clipboard, and serves
        # one from then on; it refuses MULTIPLE whole unless its pairs are whole pairs of type ATOM_PAIR; and it writes
        # None over the target of a pair whose property the server refused to write, and hands over the rest.
        text = dict(type="UTF8_STRING", format=8, value="Box text")
        require(seen["stale"] is None, f"a read from before the hold took the clipboard got {seen['stale']}")
        require(seen["on_time"] == text, f"a read from when the hold took the clipboard got {seen['on_time']}")
        require(seen["odd"] is None, f"MULTIPLE with one word of pairs got {seen['odd']}")
        require(seen["typed"] is None and seen["typed_text"]["type"] is None,
                f"MULTIPLE with pairs of type ATOM got {seen['typed']} and wrote {seen['typed_text']}")
        require(seen["bad"] == dict(type="ATOM_PAIR", format=32, value=seen["bad_named_back"]),
                f"MULTIPLE with a pair whose property is no atom: {seen['bad']}")
        require(seen["bad_text"] == text, f"the pair after the one refused got {seen['bad_text']}")
        # As the review after that found it: MULTIPLE whose pairs named the property that holds them, as one pair's
        # property, heard that it was converted, though the text written there took the place of the pairs. The hold
        # writes None over the target of that pair, leaving the pairs in their property, and hands over the rest.
        require(seen["alias"] == dict(type="ATOM_PAIR", format=32, value=seen["alias_named_back"]),
                f"MULTIPLE with a pair whose property holds the pairs: {seen['alias']}")
        require(seen["alias_text"] == text, f"the pair after the one that names the pairs got {seen['alias_text']}")
        # As the review after that found it: a read for a time one day past the server's got the text, as the hold
        # took any time after it took the clipboard. It serves from then until the server's time now, both included,
        # and at CurrentTime.
        require(seen["future"] is None,
                f"a read for a day past the server's time {seen['server_time']} got {seen['future']}")
        require(seen["now"] == text, f"a read at the server's time {seen['server_time']} got {seen['now']}")
        require(seen["current_time"] == text, f"a read at CurrentTime got {seen['current_time']}")
        # And MULTIPLE with 64 pairs converted each, while with 65 the hold, which read no more than 64, took the rest
        # for a malformed request and refused all of them. Each of 65, and of 200, is converted, but for the one of the
        # 200 that names the property that holds the pairs, whose target alone becomes None.
        many = {}
        for size in (65, 200):
            answer = seen[f"many_{size}"]
            converted = sum(got == text for got in answer["texts"])
            named = answer["named"] == dict(type="ATOM_PAIR", format=32, value=answer["named_back"])
            require(converted == len(answer["texts"]) and named,
                    f"MULTIPLE with {size} pairs converted {converted} of {len(answer['texts'])}, and "
                    f"{'named its pairs back' if named else 'named back ' + str(answer['named'])[:200]}")
            many[size] = converted
        run.checkpoint("the clipboard's owner answers timestamp, save targets and multiple as icccm has it",
                       targets=offered["value"], timestamp=stamp["value"][0], multiple=seen["MULTIPLE"]["value"],
                       stale_read=seen["stale"], on_time_read=seen["on_time"]["value"], odd_pairs=seen["odd"],
                       atom_typed_pairs=seen["typed"], unwritten_pair=seen["bad"]["value"],
                       aliased_pair=seen["alias"]["value"], server_time=seen["server_time"],
                       future_read=seen["future"], now_read=seen["now"]["value"],
                       current_time_read=seen["current_time"]["value"], many_converted=many)
        # As the review of r11 found it: while another client held the X server past the 2 s that the hold has to answer,
        # a read of STRING, which the hold never offers, for a server time that the hold had yet to hear, made it ask the
        # server for its time, which timed out: the hold took that for a lost connection and let go of the clipboard and
        # its text. The hold refuses a target that it never offers before it asks anything, and a time that it cannot
        # hear in time refuses only that read, if any: once the server goes on, a read of UTF8_STRING gets the text.
        paused_reads = {}
        for target in ("STRING", "UTF8_STRING"):
            probe = box.run(sys.executable, "-c", CLIPBOARD_REQUESTOR, target, env=env)
            require(probe.returncode == 0, f"the clipboard requestor that held the server for {target} failed: "
                                           f"{probe.stderr.decode(errors='replace')}")
            paused = json.loads(probe.stdout)
            [got] = paused["paused"]
            require(got in ((None,) if target == "STRING" else (None, text)),
                    f"a read of {target} while the server was held got {got}")
            require(paused["after"] == text,
                    f"after a read of {target} while the server was held, a read of UTF8_STRING got {paused['after']}")
            paused_reads[target] = got and got["value"]
        clipboard_holds("the hold keeps the clipboard through a held server", "Box text")
        run.checkpoint("a held x server leaves the clipboard with its owner", paused_reads=paused_reads)
        run.act("key", "Escape")
        # As the review of r12 found it: `Team ⭐` copied, all eight of its bytes on the clipboard, then a read of
        # UTF8_STRING at CurrentTime while another client held the X server past the 2 s that the hold has to answer.
        # The hold's check of the property it wrote for that read ran out of time, which it took for a lost
        # connection: it let go of the clipboard and its text, and the next read had nothing. TARGETS at CurrentTime
        # did the same, and two reads of UTF8_STRING at once, for the server's time, now and then ended the hold's
        # thread. A wait that runs out while the server is held ends that read at most, whatever its time and however
        # many come at once: after each, the hold's thread runs on, the same window owns the clipboard, and a read has
        # all eight bytes.
        star = "Team \u2b50"
        run.mouse(run.point(TEXT_CRLF_FRAME, 80, 70), "click", 1)
        run.act("key", "e")
        run.editor("13f-copy-team-star")
        run.act("key", "--delay", 20, "Tab", "End", "space", "U2B50", "ctrl+a", "ctrl+c")
        clipboard_holds("the title team and a star, eight bytes, copied", star)
        run.act("key", "Escape")
        run.unchanged("the note whose title was copied with a star is not saved")
        holder = selection_owner(clipboard)
        starred = dict(type="UTF8_STRING", format=8, value=star)
        held_reads = {}
        for target, how in (("UTF8_STRING", "current"), ("TARGETS", "current"), ("UTF8_STRING", "two")):
            case = f"{target} {'at CurrentTime' if how == 'current' else 'for the server time, twice at once'}"
            probe = box.run(sys.executable, "-c", CLIPBOARD_REQUESTOR, target, how, env=env)
            holds = threads_named(run.proc.pid, "easl-clipboard")
            owner = selection_owner(clipboard)
            read = box.run("xclip", "-o", "-selection", "clipboard", env=env)
            require(holds == 1 and owner == holder and read.returncode == 0 and read.stdout == star.encode(),
                    f"after a read of {case} while the server was held: {holds} hold threads, the clipboard's owner "
                    f"{owner} where it was {holder}, and a read of it got {read.stdout!r}, exit {read.returncode}")
            require(probe.returncode == 0, f"the clipboard requestor that held the server for {case} failed: "
                                           f"{probe.stderr.decode(errors='replace')}")
            paused = json.loads(probe.stdout)

            def fits(got):
                # None where the hold refused the read.
                if target == "TARGETS":
                    return got is None or got["type"] == "ATOM" and "UTF8_STRING" in got["value"]
                return got in (None, starred)

            require(all(map(fits, paused["paused"])),
                    f"a read of {case} while the server was held got {paused['paused']}")
            require(paused["after"] == starred,
                    f"after a read of {case} while the server was held, a read of UTF8_STRING got {paused['after']}")
            held_reads[case] = [got and got["value"] for got in paused["paused"]]
        run.checkpoint("reads at currenttime, and two at once, while the server is held leave the clipboard as it was",
                       owner=holder, bytes=len(star.encode()), paused_reads=held_reads)
        # `A|B`, Ctrl+V while the clipboard's owner has stopped, then `!`: the paste lands where it was asked for, in
        # Find's query and in the switcher's filter.
        for name, opens, text in (("find", "slash", "F"), ("switcher", "b", "S")):
            run.act("key", opens)
            run.typed("AB")
            landed = stalled_paste(f"{name}-late", text)
            run.act("key", "--delay", 20, "Left", "ctrl+v")
            run.typed("!")
            landed()
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
            clipboard_holds(f"{name}'s stalled paste", f"A{text}!B")
            run.act("key", "Escape")
        # `A|B` in Find, Ctrl+V while the clipboard's owner has stopped, then `A` copied and Ctrl+V again at the same
        # place: the second paste reads what was copied, not what the stopped owner brings once it goes on, while the
        # first still waits for that, and they land in the order asked for.
        run.act("key", "slash")
        run.typed("AB")
        owner, resume = clipboard_owner(clipboard, "P", "find-copied-between")
        os.kill(owner.pid, signal.SIGSTOP)
        run.act("key", "--delay", 20, "Left", "ctrl+v", "shift+Home", "ctrl+c", "Right", "ctrl+v")
        time.sleep(SETTLE_S)
        # The owner answers the first paste, then exits: the clipboard is the viewer's since the copy.
        resume()
        time.sleep(0.6)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("find's pastes around a copy land in the order asked for", "APAB")
        run.act("key", "Escape")
        # `abcd` in Find, a paste over its start, its end, or all of it, while the clipboard's owner has stopped, then
        # Ctrl+A and Ctrl+V: had the first landed at once, the second would replace what it brought, and so it does once
        # both land, `P`. Ctrl+A and Ctrl+V twice, with no key between, land one after the other, `PP`.
        for name, keys, pasted in (("start", ["Home", "shift+Right", "shift+Right", "ctrl+v", "ctrl+a"], "P"),
                                   ("end", ["shift+Left", "shift+Left", "ctrl+v", "ctrl+a"], "P"),
                                   ("all", ["ctrl+a", "ctrl+v", "ctrl+a"], "P"),
                                   ("all-twice", ["ctrl+a", "ctrl+v"], "PP")):
            run.act("key", "slash")
            run.typed("abcd")
            landed = stalled_paste(f"find-over-{name}", "P")
            run.act("key", "--delay", 20, *keys, "ctrl+v")
            landed()
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
            clipboard_holds(f"find's waiting paste over {name}, then ctrl+a and ctrl+v", pasted)
            run.act("key", "Escape")
        # `abcd` in Find, a paste at its start while the clipboard's owner has stopped, then Ctrl+A, and the owner goes on
        # before the second Ctrl+V: the selection, chosen anew over where the first paste lands, holds what it brings, as
        # it would had that landed at once, so the second paste replaces it all, `P`, not `PP`.
        run.act("key", "slash")
        run.typed("abcd")
        landed = stalled_paste("find-released-between", "P")
        run.act("key", "--delay", 20, "Home", "ctrl+v", "ctrl+a")
        landed()
        run.act("key", "ctrl+v")
        time.sleep(0.6)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("find's paste that lands between ctrl+a and ctrl+v, then ctrl+v", "P")
        run.act("key", "Escape")
        # `abc` in Find: `b` cut while another client takes the clipboard back and hands over `P` instead, so that the
        # clipboard never takes `b`, then Ctrl+A over `ac` and Ctrl+V of that `P`. A refused Cut acts as if Ctrl+X had
        # done nothing, so Ctrl+A selects all of `abc`, which the paste replaces: `P`, where `b` came back after it
        # before.
        end_owner = clipboard_taker(clipboard, "find-cut-inside-paste", "late", "P", "0")
        run.act("key", "slash")
        run.typed("abc")
        # Held only until that client has taken the clipboard back from the Cut, so that its read back asks that client.
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 20, "Left", "shift+Left", "ctrl+x", "ctrl+a")
            clipboard_holds("the external owner has P before Paste", "P")
            time.sleep(SETTLE_S)
            run.act("key", "ctrl+v")
        time.sleep(0.6)
        end_owner()
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("ctrl+a after a cut that the clipboard refuses selects its text too", "P")
        run.act("key", "Escape")
        # As the review found it: `AB` in Find, all of it selected, a paste of `P` that waits over it, then `!` typed
        # between `A` and `B` while they still showed, which the paste took in and replaced. A waiting paste takes what
        # it replaces away at once, and keys act as if it had landed: Home and Right go past `P`, so `!` stays, `P!`.
        run.act("key", "slash")
        run.typed("AB")
        landed = stalled_paste("find-typed-inside", "P")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v", "Home", "Right")
        run.typed("!")
        landed()
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("text typed inside what a waiting paste replaces stays", "P!")
        run.act("key", "Escape")
        # An empty query, and two pastes with no Ctrl+A between them: both land, `PP`, then `!` typed after them.
        run.act("key", "slash")
        landed = stalled_paste("find-empty-twice", "P")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+v")
        landed()
        run.typed("!")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("two pastes into an empty query with no select all between both land", "PP!")
        run.act("key", "Escape")
        # As the review found each: in an empty query, a paste of `P` that waits, then Ctrl+A and `X`, which kept the
        # paste before it, `PX`; in `AB`, a paste of `P` between the letters that waits, Ctrl+A, another paste of `P`,
        # and `!` typed between the letters, which kept the first paste too, `PP!`; and in `AB`, all of it under a paste
        # of `P` that waits, `!` typed between the letters, then `A` deleted, which put the paste after `!`, `!P`. Text
        # typed over all of what a waiting paste brings replaces it, `X`, and text typed inside stays after it, `P!`.
        # Keys act as if the paste had landed when Ctrl+V was pressed, so Home and Delete after `!` take its `P`: `!`.
        # And as the review after found it: in `AB`, a paste of `P` that waits, then Ctrl+A, Backspace and `X`, which
        # kept the paste, `PX`: Backspace over all of what it brings takes it too, `X`.
        for name, start, keys, typed, after, expected in (
                ("find-empty-all-typed-over", "", ["ctrl+v", "ctrl+a"], "X", [], "X"),
                ("find-pastes-between-and-over-all", "AB", ["Left", "ctrl+v", "ctrl+a", "ctrl+v", "Home", "Right"],
                 "!", [], "P!"),
                ("find-typed-inside-then-start-deleted", "AB", ["ctrl+a", "ctrl+v", "Home", "Right"], "!",
                 ["Home", "Delete"], "!"),
                ("find-all-erased-then-typed", "AB", ["ctrl+v", "ctrl+a", "BackSpace"], "X", [], "X")):
            run.act("key", "slash")
            if start:
                run.typed(start)
            landed = stalled_paste(name, "P")
            run.act("key", "--delay", 20, *keys)
            run.typed(typed)
            if after:
                run.act("key", "--delay", 20, *after)
            landed()
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
            clipboard_holds(f"{name}: what lands is as if the paste had landed at once", expected)
            run.checkpoint(name, copied=expected)
            run.act("key", "Escape")
        # As the review found it: a paste of `A\r\r\nB` into Find, whose first line is `A\r`, kept `A`: the `\r` left on
        # its own once `\r\n` became `\n` went too. Find takes `A\r`, which Ctrl+C copies.
        clipboard_owner(clipboard, "A\r\r\nB", "find-lone-cr")
        run.act("key", "slash")
        run.act("key", "ctrl+v")
        time.sleep(0.6)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("a paste of a, cr, cr lf and b into find keeps the lone cr", "A\r")
        run.checkpoint("find-lone-cr", copied="A\r")
        run.act("key", "Escape")
        # As the review found it: `Team` in Find, then Ctrl+A, a paste of `Refusals` that waits, and Return, which chose
        # the Team note before the paste matched anew. Return waits for the paste, then chooses the Refusals note, whose
        # text `e` edits: `xyz`. Home fits the board again, the Refusals note selected.
        run.act("key", "slash")
        run.typed("Team")
        landed = stalled_paste("find-paste-return", "Refusals")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+v", "Return")
        time.sleep(SETTLE_S)
        landed()
        run.act("key", "e")
        run.editor("13h-find-paste-return-chose")
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("return after a paste into find chooses from what the paste matches", "xyz")
        run.act("key", "--delay", 20, "Escape", "Home")
        run.look("13i-find-paste-return-fit", TEXT_REFUSALS_FRAME)
        run.unchanged("choosing in find writes nothing")
        # Find's query, 1,400 bytes from two pastes, all cut while the read back that would confirm the write cannot set
        # up its connection in time: all of it comes back, though a field of one line takes at most 1 KiB of a paste.
        clipboard_owner(clipboard, TEXT_SEVEN_HUNDRED, "find-seven-hundred")
        run.act("key", "slash")
        run.act("key", "--delay", 20, "ctrl+v", "ctrl+v")
        time.sleep(0.6)
        with read_back_waits(viewer_env):
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+x")
            time.sleep(CUT_REFUSED_S)
        time.sleep(SETTLE_S)
        run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
        clipboard_holds("a refused cut brings all of find's query back", TEXT_SEVEN_HUNDRED * 2)
        run.act("key", "Escape")
        run.unchanged("find writes nothing", before)

        def cut_z(label):
            """Opens the editor on `xyz`, with the caret at its end."""
            run.mouse(run.point(TEXT_REFUSALS_FRAME, 80, 40), "click", 1)
            run.act("key", "e")
            run.editor(label)

        def back_by(label, asked, by):
            """Ctrl+A and Ctrl+C `by` seconds after `asked`: the cut `z` must be back by then."""
            wait = asked + by - time.monotonic()
            require(wait > 0, f"{label}: the check came {-wait:.2f} s late")
            time.sleep(wait)
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+c")
            clipboard_holds(label, "xyz")

        # Each way that a Cut's write fails on X11, on its own, each cutting `z` from `xyz`. Another client takes the
        # clipboard back and says at once that it holds no such text: `z` is back well within the 2 s that a write has.
        cut_z("14a-refused-at-once")
        end_refuser = clipboard_taker(clipboard, "refuser", "refuse")
        # Held only until the refuser has taken the clipboard back from the Cut, so that its read back asks the refuser,
        # which stays until it has surely answered: a request that reaches it as it ends is never answered.
        with read_back_waits(viewer_env):
            asked = time.monotonic()
            run.act("key", "--delay", 20, "ctrl+End", "shift+Left", "ctrl+x")
            time.sleep(0.3)
        time.sleep(max(0, asked + 0.9 - time.monotonic()))
        end_refuser()
        back_by("a cut that the clipboard's owner refuses comes back at once", asked, 1.2)
        run.act("key", "Escape")
        # The read back cannot set up its connection: it gives up at the 2 s that a write has, long before the 4 s after
        # which a Cut hears no more of its write, and `z` is back by then, while the setup still stalls.
        cut_z("14b-read-back-setup-stalls")
        with read_back_waits(viewer_env):
            asked = time.monotonic()
            run.act("key", "--delay", 20, "ctrl+End", "shift+Left", "ctrl+x")
            back_by("a cut whose read back cannot set up its connection comes back at its 2 s", asked, 2.6)
        run.act("key", "Escape")
        # Another client takes the clipboard back and hands `z` over, but holds the X server for 2.4 s first, so that the
        # read back's last reply, with `z`, comes past its 2 s: the write did not take in time, and `z` is back.
        cut_z("14c-read-back-reply-late")
        end_late = clipboard_taker(clipboard, "late-owner", "late", "z", "2.4")
        with read_back_waits(viewer_env):
            asked = time.monotonic()
            run.act("key", "--delay", 20, "ctrl+End", "shift+Left", "ctrl+x")
            time.sleep(0.3)
        time.sleep(max(0, asked + 3.2 - time.monotonic()))
        end_late()
        back_by("a cut whose read back hears its text only past its 2 s comes back", asked, 3.6)
        run.act("key", "Escape")
        run.unchanged("the note whose letter each failed write brought back is as it was")

        # `hold`: Ctrl+V, then Save, while the paste's read cannot set up its connection. The read gives up at its 4 s,
        # and its thread ends, and the Save that waited for it is not sent, not even once the read could have gone on.
        # Then a paste lands, and Save writes it.
        clipboard_owner(clipboard, "pasted", "slow-paste")
        run.mouse(run.point(TEXT_SLOW_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        run.editor("15-slow-paste")
        threads = reading_threads(run.proc.pid)
        with read_back_waits(viewer_env):
            asked = time.monotonic()
            run.act("key", "--delay", 20, "ctrl+End", "ctrl+v", "ctrl+Return")
            until("the paste's read starts", run.proc, lambda: require(reading_threads(run.proc.pid) > threads, "not yet"))
            until("the paste's read gives up", run.proc,
                  lambda: require(reading_threads(run.proc.pid) <= threads, "not yet"))
            gave_up = time.monotonic() - asked
            require(gave_up <= CLIPBOARD_WAIT_S, f"the paste's read went on {gave_up:.2f} s, past its 4 s")
            time.sleep(max(0, asked + 5.5 - time.monotonic()))
        time.sleep(1)
        run.unchanged("a save that waited for a paste whose read gave up sends nothing")
        run.checkpoint("a paste whose read cannot set up its connection gives up in time", gave_up_s=round(gave_up, 2))
        run.act("key", "ctrl+v")
        time.sleep(0.6)
        run.save("save the slow note once a paste lands", rows[TEXT_SLOW], opening, markdown="holdpasted")

        # A note that the host holds longer than typing may make one, all cut while the read back that would confirm
        # the write cannot set up its connection in time, then `!`: while the Cut's text may come back, `!` shows no
        # room, and says nothing, as whether it has room is for the Cut's answer to settle. Once the text is back, after
        # the 4 s after which a Cut hears no more of its write, `!` goes in place of all of it, as it would had the
        # refusal come at once (r10), and Save writes `!`.
        reads = sum(request["method"] == "object.get" for request in run.requests())
        run.mouse(run.point(TEXT_FULL_FRAME, 50, 40), "click", 1)
        run.act("key", "e")
        until("the editor reads the long note whole", run.proc, lambda: require(
            sum(request["method"] == "object.get" for request in run.requests()) > reads, "not yet"))
        time.sleep(1)
        run.editor("16-full-note")
        with read_back_waits(viewer_env):
            asked = time.monotonic()
            run.act("key", "--delay", 20, "ctrl+a", "ctrl+x")
            time.sleep(0.3)
            run.typed("!")
            time.sleep(CUT_REFUSED_S)
        time.sleep(max(0, asked + CLIPBOARD_WAIT_S + SETTLE_S - time.monotonic()))
        run.save("a note longer than typing makes takes ! over all of its cut text once that comes back",
                 rows[TEXT_FULL], opening, markdown="!")
        # The viewer's own hold on the clipboard, which has the cut note's text, takes no turns of its own while nothing
        # is asked of it, as the viewer idled before it held anything; and the viewer quits at once with it, as no
        # clipboard manager runs for it to hand the text over to.
        quiet(run.proc)
        holding = run.detail["perf"]["holding_idle"] = idle(run.proc.pid)
        require(holding["cpu_ms"] <= calm["cpu_ms"] + IDLE_SLACK_MS
                and holding["slices"] <= 2 * calm["slices"] + IDLE_SLACK_SLICES,
                f"the viewer holding the clipboard idled at {holding}, against {calm} before it held it")
        quitting = run.detail["perf"]["holding_quit_ms"] = quit_ms(run.window)
        require(quitting < STALLED_QUIT_MS, f"quit took {quitting} ms while the viewer held the clipboard")
        run.detail["writes"] = run.writes()

    # As the review found it: `Team` cut, then the viewer quit while a clipboard manager asked for the text with
    # MULTIPLE, naming UTF8_STRING and a property of its own in a property of pairs. The hold refused it, the manager
    # kept nothing, and the text went with the viewer. The hold names MULTIPLE among what it offers and hands the text
    # over in the property named: the manager keeps `Team` once the viewer has quit, cleanly and in time, and another
    # client pastes it from the manager. As the next review found it: a manager that says it is done as soon as it is
    # asked, while another client reads `Team` before the manager asks with MULTIPLE. The hold took that read for the
    # hand-over and ended, and the manager kept nothing; it serves until the manager has the text itself. As the review
    # after found it: a manager that takes the clipboard, then says some ms later that it is done. The hold ended as the
    # clipboard was taken, the manager told a window that was gone, and Xlib ended it, with `Team`. The hold's window
    # stays until the manager has both taken the clipboard and said that it kept the text, in either order, which it
    # says naming the property that the hold named, not None; and the viewer still quits inside STALLED_QUIT_MS. As the
    # review after that found it: a manager that says it is done naming None as soon as it is asked, as Plasma's does,
    # before another client reads `Team` and it asks with MULTIPLE and takes the clipboard. The hold took None for the
    # end of the hand-over and ended, and the manager kept nothing; None ends it no sooner, and the manager keeps `Team`.
    for name, mode in (("text-manager", ()), ("text-manager-early", ("early",)),
                       ("text-manager-plasma", ("plasma",))):
        plasma = mode == ("plasma",)
        ready = box.scratch / f"{name}.ready"
        manager, _ = stack.enter_context(box.child(name, sys.executable, "-c", CLIPBOARD_MANAGER, ready, *mode,
                                                   env=env))
        until("the clipboard manager runs", manager, lambda: require(ready.exists(), "not yet"))
        with box.child(f"notes-{name}", viewer, "--socket", box.scratch / "text.sock", "--board", board,
                       env=env) as (proc, _):
            run = NoteEdits(name, receipt, Window(box, display, proc), endpoint, board,
                            lambda: [p for _, kind, p in wire.records() if kind == "request"])
            # The wire holds what the earlier text viewers wrote too.
            run.count = len(run.writes())
            run.look("01-fit", TEXT_NOTE_FRAME, selected=False)
            run.mouse(run.point(TEXT_CRLF_FRAME, 80, 70), "click", 1)
            run.act("key", "e")
            run.editor("02-crlf-note")
            run.act("key", "--delay", 20, "Tab", "ctrl+a", "ctrl+x")
            clipboard_holds("the cut title is on the clipboard", "Team")
            time.sleep(SETTLE_S)
            run.act("key", "Escape")
            run.unchanged("the note whose title was cut is not saved")
            perf = "plasma_manager_quit_ms" if plasma else "manager_quit_ms"
            quitting = run.detail["perf"][perf] = quit_ms(run.window)
        told = Path(f"{ready}.told")
        until(f"{name}: the clipboard manager says it is done", manager,
              lambda: require(told.exists() and told.read_text(), "not yet"))
        told_in = int(told.read_text())
        if plasma:
            require(told_in == 0, f"{name}: the clipboard manager said it kept the text in {told_in}, not None")
        else:
            require(told_in != 0, f"{name}: the clipboard manager said it kept nothing")
        saved = Path(f"{ready}.saved")
        # An early manager asks with MULTIPLE only once its reader has the text, which may be once the viewer is gone.
        until(f"{name}: the clipboard manager hears the answer to MULTIPLE", manager,
              lambda: require(saved.exists(), "not yet"))
        kept = saved.read_bytes()
        require(kept == b"Team", f"{name}: the clipboard manager kept {kept!r} of the cut title")
        detail = dict(quit_ms=quitting, kept=kept.decode(), told_in=told_in,
                      order="done first, naming None" if plasma else "done first" if mode
                      else "taken first, done 5 ms later")
        if mode:
            read = Path(f"{ready}.read")
            read = read.read_bytes() if read.exists() else None
            require(read == b"Team", f"{name}: the client that read before the manager asked got {read!r}")
            detail.update(read_before_the_manager=read.decode())

        def pasted():
            paste = box.run("xclip", "-o", "-selection", "clipboard", env=env)
            require(paste.returncode == 0 and paste.stdout == b"Team",
                    f"{name}: a paste once the viewer quit brought {paste.stdout!r}, exit {paste.returncode}")

        until(f"{name}: a paste from the clipboard manager", manager, pasted)
        require(manager.poll() is None, f"{name}: the clipboard manager ended, exit {manager.returncode}")
        require(quitting < STALLED_QUIT_MS, f"{name}: quit took {quitting} ms while handing the clipboard over")
        run.checkpoint("the clipboard manager keeps the cut title once the viewer quits", **detail)
        box.stop(manager)

    # As the review after that found it: a clipboard manager that has stopped, which owns CLIPBOARD_MANAGER but answers
    # nothing, held the quitting viewer for all of the 100 ms that its hold gave the hand-over, twice what a quit may
    # take. The viewer's close gives the hold one deadline, 20 ms after it begins, past which nothing holds the viewer:
    # it quits inside STALLED_QUIT_MS, and the text that the manager never asked for goes with it.
    name = "text-manager-stalled"
    ready = box.scratch / f"{name}.ready"
    manager, _ = stack.enter_context(box.child(name, sys.executable, "-c", CLIPBOARD_MANAGER, ready, env=env))
    until("the clipboard manager runs", manager, lambda: require(ready.exists(), "not yet"))
    with box.child(f"notes-{name}", viewer, "--socket", box.scratch / "text.sock", "--board", board,
                   env=env) as (proc, _):
        run = NoteEdits(name, receipt, Window(box, display, proc), endpoint, board,
                        lambda: [p for _, kind, p in wire.records() if kind == "request"])
        run.count = len(run.writes())
        run.look("01-fit", TEXT_NOTE_FRAME, selected=False)
        run.mouse(run.point(TEXT_CRLF_FRAME, 80, 70), "click", 1)
        run.act("key", "e")
        run.editor("02-crlf-note")
        run.act("key", "--delay", 20, "Tab", "ctrl+a", "ctrl+x")
        clipboard_holds("the cut title is on the clipboard", "Team")
        time.sleep(SETTLE_S)
        run.act("key", "Escape")
        run.unchanged("the note whose title was cut is not saved")
        os.kill(manager.pid, signal.SIGSTOP)
        try:
            quitting = run.detail["perf"]["stalled_manager_quit_ms"] = quit_ms(run.window)
        finally:
            # Stopped, it would take no SIGTERM.
            manager.kill()
    require(quitting < STALLED_QUIT_MS, f"{name}: quit took {quitting} ms while the clipboard manager had stopped")
    run.checkpoint("the viewer quits in time though the clipboard manager has stopped", quit_ms=quitting)
    box.stop(manager)


def prove_notes(box, viewer, easld, receipt, save):
    root = box.scratch / "notes-board"
    root.mkdir()
    board = seed(box.home, root, NOTES_CARDS)
    box.identities[board] = "<notes-board>"
    # Another board holds the long note too, at the same revision with the same start but another tail, and sorts first
    # by ID, as the host looks for an object.get's ID without a board.
    foreign_root = next(path for path in (box.scratch / f"notes-foreign-{n}" for n in count())
                        if board_id(path) < board)
    foreign_root.mkdir()
    foreign = seed(box.home, foreign_root, [card(NOTES_LONG, "note", NOTES_LONG_FRAME, 2, 1, title="Long",
                                                 markdown=NOTES_FOREIGN_TEXT)])
    box.identities[foreign] = "<notes-foreign-board>"
    remote = box.scratch / "notes-remote"
    endpoint = remote / ".local" / "state" / "easl" / "easl.sock"
    endpoint.parent.mkdir(mode=0o700, parents=True)
    bin_dir = box.scratch / "notes-bin"
    bin_dir.mkdir(mode=0o700)
    calls, traffic = box.scratch / "notes-calls.jsonl", box.scratch / "notes-traffic.jsonl"
    save_json(bin_dir / "ssh.json", dict(calls=str(calls), traffic=str(traffic), home=str(remote), prefix=SSH_ARGS,
                                         sockets={SSH_SOCKET_WORDS[None]: str(endpoint)}))
    fake_ssh = bin_dir / "ssh"
    fake_ssh.write_text(f"#!{sys.executable}{FAKE_SSH}", encoding="utf-8")
    fake_ssh.chmod(0o700)
    with ExitStack() as stack:
        stack.enter_context(box.daemon("notes-easld", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the notes board")
        require(rpc(endpoint, "board.open", root=str(foreign_root))["board"] == foreign,
                "easld did not open the foreign board")
        ours, theirs = (object_on(endpoint, id, NOTES_LONG) for id in (board, foreign))
        require(theirs["rev"] == ours["rev"] and theirs["props"] == ours["props"],
                "the two boards list their long notes apart")
        foreign_note = rpc(endpoint, "object.get", board=foreign, id=NOTES_LONG)["object"]
        require(foreign_note["props"]["markdown"] == NOTES_FOREIGN_TEXT, "the foreign board's long note is not whole")
        display, env = software_display(box, stack)
        proxy = box.scratch / "notes.sock"
        wire = LiveWire(proxy, endpoint).start(box, stack)
        with box.child("notes-socket", viewer, "--socket", proxy, "--board", board, env=env) as (proc, _):
            run = NoteEdits("socket", receipt, Window(box, display, proc), endpoint, board,
                            lambda: [p for _, kind, p in wire.records() if kind == "request"])
            # The clipboard's owners live as long as the notes' display, as an answer case's do.
            clipboard = SimpleNamespace(box=box, name="notes", stack=stack, env=env)
            socket_viewer = prove_notes_socket(run, wire, root, clipboard)
            run.window.quit()
            run.detail["writes"] = run.writes()
        # The viewer named no other board, whose long note is as it was.
        require(all(p["params"].get("board") != foreign for _, kind, p in wire.records() if kind == "request"),
                "the viewer named the foreign board")
        require(rpc(endpoint, "object.get", board=foreign, id=NOTES_LONG)["object"] == foreign_note,
                "the foreign board's long note changed")
        run.detail["foreign"] = dict(id=NOTES_LONG, rev=foreign_note["rev"], characters=len(NOTES_FOREIGN_TEXT))
        save()
        prove_text_editing(box, viewer, endpoint, receipt, stack, display, env)
        save()

        def relay_traffic():
            return [json.loads(line) for line in traffic.read_text().splitlines()] if traffic.exists() else []

        def board_relays():
            return list(dict.fromkeys(row["pid"] for row in relay_traffic()
                                      if row["request"]["method"] == "board.get"))

        env = dict(env, PATH=f"{bin_dir}:{os.defpath}")
        with box.child("notes-ssh", viewer, "--ssh", SSH_TARGET, "--board", board, env=env) as (proc, _):
            run = NoteEdits("ssh", receipt, Window(box, display, proc), endpoint, board,
                            lambda: [row["request"] for row in relay_traffic()])
            current = run.snapshot()
            run.look("01-fit-after-the-socket-notes", NOTES_KEEP_FRAME, selected=False)
            run.act("key", "ctrl+z")
            run.unchanged("a new viewer cannot undo the socket's notes", current)
            run.act("key", "ctrl+shift+n")
            run.editor("02-relay-editor")
            run.typed("q b")
            run.act("key", "ctrl+z", "Escape")
            run.unchanged("escape over the relay", current)
            run.act("key", "ctrl+shift+n")
            run.typed("Relay")
            run.act("key", "Tab")
            run.typed("via ssh")
            create, note = run.create(current, "Relay", "via ssh")
            require(create["viewer"] != socket_viewer, "the socket and ssh windows used the same viewer history")
            run.act("key", "e")
            run.editor("03-relay-edit")
            run.typed(" too")
            edit = run.save("relay edit", note, current["opening"], markdown="via ssh too")
            delete = run.delete("relay delete", "Delete", note["id"], current["opening"])
            notes_history(run, create, edit, delete, note["id"], "via ssh", "via ssh too")

            run.act("key", "ctrl+shift+n")
            run.typed("Lost")
            run.editor("04-draft-before-the-relay-stops")
            followers = board_relays()
            require(len(followers) == 1, "expected one relay following the board before retry")
            os.kill(followers[0], signal.SIGKILL)
            time.sleep(SETTLE_S)
            run.act("key", "ctrl+Return")
            run.unchanged("save after the relay stopped")
            run.editor("05-disconnected-editor-keeps-the-draft")
            # Ctrl+R reconnects from the editor, which keeps the draft for the new link to save.
            run.act("key", "ctrl+r")

            def reread():
                pids = board_relays()
                require(len(pids) == 2 and pids[:1] == followers, "the viewer has not read the board again")

            until("reconnect from the editor", run.proc, reread)
            time.sleep(SETTLE_S)
            run.editor("06-reconnected-editor-keeps-the-draft")
            later, lost = run.create(run.snapshot(), "Lost", "")
            run.undo("undo the save after reconnect", "ctrl+z", "undo", later,
                     lambda: run.gone("undo the save after reconnect", lost["id"]))
            run.act("key", "ctrl+z")
            run.unchanged("reconnect clears the viewer's earlier history", run.snapshot())
            run.look("07-reconnected", NOTES_KEEP_FRAME, selected=False)
            run.window.quit()
            run.detail["writes"] = run.writes()
        relays = [json.loads(line) for line in calls.read_text().splitlines()]
        pids = board_relays()
        require(all(call["args"] == SSH_ARGS + [SSH_SOCKET_WORDS[None]] for call in relays),
                f"relay calls: {relays}")
        requests = relay_traffic()
        previews = [row["request"] for row in requests if row["pid"] not in pids]
        require(previews and all(req["method"] == "object.get" and
                                 req["params"] == dict(board=board, id=NOTES_LONG) for req in previews),
                f"non-follower relays did more than read the long note: {previews}")
        retried = [row["request"]["method"] for row in requests
                   if row["pid"] == pids[1] and row["request"]["method"] not in (*READS, "board.list")]
        require(retried == ["object.create", "board.undo"], f"the retry sent writes of its own: {retried}")
        require(all(not Path(f"/proc/{relay['pid']}").exists() for relay in relays), "a relay outlived its viewer")
        run.detail["relay"] = dict(args=relays[0]["args"], writes=run.count, reaped=True, reconnects=1,
                                   retried=retried, preview_reads=len(previews))

        # A capture has no host: the editor does not open, and nothing is deleted.
        captured = box.scratch / "notes-capture.ndjson"
        captured.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=run.snapshot())) + "\n",
                            encoding="utf-8")
        with box.child("notes-capture", viewer, "--reply", captured, "--board", board, env=env) as (proc, _):
            run = NoteEdits("capture", receipt, Window(box, display, proc), endpoint, board, list)
            run.look("00-capture-ready", NOTES_KEEP_FRAME, selected=False)
            run.mouse(run.point(NOTES_KEEP_FRAME, 60, 70), "click", 1)
            run.look("01-capture-selects", NOTES_KEEP_FRAME)
            run.act("key", "--delay", 20, "ctrl+shift+n", "e", "Delete", "BackSpace", "ctrl+z")
            time.sleep(SETTLE_S)
            run.look("02-capture-opens-no-editor-and-deletes-nothing", NOTES_KEEP_FRAME)
            run.window.quit()


MULTI_LEFT, MULTI_RIGHT, MULTI_TERMINAL = "obj_multi_left", "obj_multi_right", "obj_multi_terminal"
MULTI_FRAMES = ((120, 110, 124, 100), (296, 144, 128, 96), (560, 116, 144, 110))
# A group whose frame fits its two members, with its 32-unit header above them, below the notes that the journey groups;
# a note to carry, and an arrow whose ends are both free points, beside it.
MULTI_GROUP, MULTI_INNER = "obj_multi_group", ("obj_multi_inner_a", "obj_multi_inner_b")
MULTI_INNER_FRAMES = ((150, 386, 100, 64), (290, 394, 100, 64))
MULTI_GROUP_FRAME = (126, 330, 288, 152)
MULTI_CARRIER, MULTI_ARROW = "obj_multi_carrier", "obj_multi_arrow"
MULTI_CARRIER_FRAME = (560, 260, 100, 60)
MULTI_ARROW_POINTS = ((520, 360), (660, 440))
MULTI_ARROW_FRAME = (520, 360, 140, 80)
MULTI_CARDS = [
    card(MULTI_LEFT, "note", MULTI_FRAMES[0], 2, 1, title="Left", markdown="Keep this text"),
    card(MULTI_RIGHT, "note", MULTI_FRAMES[1], 3, 1, title="Right", markdown="Keep this too"),
    card(MULTI_TERMINAL, "terminal", MULTI_FRAMES[2], 4, 1, title="Protected"),
    card("obj_fit_origin", "note", (0, 0, 40, 40), 2, 1, title="Fit origin"),
    card("obj_fit_extent", "note", (760, 480, 40, 40), 2, 1, title="Fit extent"),
    card(MULTI_GROUP, "group", MULTI_GROUP_FRAME, 0, 1, title="Inside", members=list(MULTI_INNER), padding=24),
    *(card(id, "note", rect, 2, 1, title=f"Inner {id[-1].upper()}", markdown="")
      for id, rect in zip(MULTI_INNER, MULTI_INNER_FRAMES)),
    card(MULTI_CARRIER, "note", MULTI_CARRIER_FRAME, 2, 1, title="Carrier", markdown="Moves with the arrow"),
    card(MULTI_ARROW, "arrow", MULTI_ARROW_FRAME, 3, 1,
         **dict(zip(("from", "to"), (dict(point=list(point)) for point in MULTI_ARROW_POINTS)))),
]


def prove_multiselect_socket(run, wire):
    def layout(snapshot):
        return {o["id"]: (tuple(o["frame"][axis] for axis in "xywh"), o["type"], o["props"])
                for o in snapshot["objects"]}

    def translated_layout(scene, ids, delta):
        return {id: (translated(rect, delta) if id in ids else rect, kind, props)
                for id, (rect, kind, props) in scene.items()}

    def click(rect, shift=False):
        chord = ("keydown", "Shift_L", "click", 1, "keyup", "Shift_L") if shift else ("click", 1)
        run.mouse(run.point(rect, 22, 48), *chord)

    def rings(label, scene, *selected):
        def check(image):
            require(not scrimmed(run.window, image), "a modal is open")
            samples = {}
            for id, ((x, y, w, h), _, _) in scene.items():
                x, y = run.point((x, y), 0, 0)
                # Sample each edge away from corners, handles, and any members inside a group's frame.
                across = range(x + w // 4, x + w // 4 + 8)
                down = range(y + h // 4, y + h // 4 + 8)
                edges = [
                    max(sum(match(image.getpixel((col, row)), "selected") for col in across)
                        for row in range(edge - 2, edge + 3)) for edge in (y, y + h)
                ] + [
                    max(sum(match(image.getpixel((col, row)), "selected") for row in down)
                        for col in range(edge - 2, edge + 3)) for edge in (x, x + w)
                ]
                require(all(n >= 7 if id in selected else n == 0 for n in edges),
                        f"{label}: {id} has accent on {edges} of 8 pixels per edge, expected selection {selected}")
                samples[id] = edges
            return dict(selected=selected, ring_pixels=samples)

        return frame(run.window, run.receipt, f"multiselect-{label}", check, run.started)

    current = run.snapshot()
    require(current.get("opening"), "the multiselect fixture has no named opening")
    original = layout(current)
    left, right, terminal = MULTI_FRAMES
    members = (MULTI_LEFT, MULTI_RIGHT)
    run.look("multiselect-fit", left, selected=False)
    run.unchanged("initial fit", current)
    perf = run.detail["perf"] = dict(ui_budget_ms=50, ui_ms={}, idle=idle(run.proc.pid))
    run.detail["initial"] = dict(fields(current), opening=current["opening"])

    def measured(label, action, check):
        start = ui_cpu_ms(run.proc.pid)
        action()
        result = check()
        spent = ui_cpu_ms(run.proc.pid) - start
        perf["ui_ms"][label] = round(spent, 3)
        require(spent < perf["ui_budget_ms"], f"{label} used {spent:.1f} ms of viewer UI CPU")
        return result

    def resting(label):
        sample = perf[label] = idle(run.proc.pid)
        baseline = perf["idle"]
        require(sample["cpu_ms"] <= baseline["cpu_ms"] + IDLE_SLACK_MS
                and sample["slices"] <= 2 * baseline["slices"] + IDLE_SLACK_SLICES,
                f"{label}: {sample} at idle, against {baseline} before selection")

    def near(got, want):
        """`got` is `want`, but for numbers within 0.05: X11's scaled pointer need not land on whole board units, and a
        free arrow's ends move with its frame."""
        if isinstance(want, (int, float)) and not isinstance(want, bool):
            return isinstance(got, (int, float)) and abs(got - want) < 0.05
        if isinstance(want, dict):
            return isinstance(got, dict) and got.keys() == want.keys() and all(near(got[k], want[k]) for k in want)
        if isinstance(want, (list, tuple)):
            return isinstance(got, (list, tuple)) and len(got) == len(want) and all(map(near, got, want))
        return got == want

    def persisted(label, expected):
        nonlocal current

        def probe():
            after = run.snapshot()
            require(after["opening"] == current["opening"] and after["revision"] == current["revision"] + 1,
                    f"{label}: expected one board revision after {current['revision']}, got {after['revision']}")
            seen = layout(after)
            require(seen.keys() == expected.keys() and all(
                seen[id][1] == kind and near(seen[id][2], props) and near(seen[id][0], rect)
                for id, (rect, kind, props) in expected.items()), f"{label}: host holds {seen}, expected {expected}")
            return after

        current = until(label, run.proc, probe)
        run.detail["checkpoints"][label] = dict(fields(current), opening=current["opening"], writes=run.count)

    def op(method, **params):
        return dict(method=method, params=params)

    def ordered(ops):
        return sorted(ops, key=lambda o: (o["method"], o["params"].get("id", "")))

    def batch(label, action, *expected):
        def ack():
            nonlocal last
            request = run.sent("object.batch")
            p = request["params"]
            require(p.keys() == {"board", "opening", "rev", "viewer", "step", "ops"}
                    and p["board"] == run.board and p["opening"] == current["opening"]
                    and type(p["rev"]) is int and p["rev"] == current["revision"]
                    and isinstance(p["viewer"], str) and p["viewer"]
                    and type(p["step"]) is int and p["step"] > 0
                    and (last is None or (last["viewer"] == p["viewer"] and last["step"] < p["step"])),
                    f"{label}: wrong batch scope {request}")
            normalized = []
            for operation in p["ops"]:
                q = operation["params"]
                if operation["method"] == "layout.translate":
                    # Fit can be just below 100% even when the footer rounds it to 100%.
                    operation = dict(operation, params=dict(q, ids=sorted(q["ids"]),
                                                            dx=round(q["dx"], 2), dy=round(q["dy"], 2)))
                elif operation["method"] == "object.create":
                    props = q["props"]
                    operation = dict(operation, params=dict(q, props=dict(props, members=sorted(props["members"]))))
                normalized.append(operation)
            require(ordered(normalized) == ordered(expected), f"{label}: wrong batch ops {p['ops']}")

            request_index = next(i for i, (_, kind, payload) in enumerate(wire.records())
                                 if kind == "request" and payload is request)

            def response():
                replies = [p for _, kind, p in wire.records()[request_index + 1:]
                           if kind == "reply" and p["id"] == request["id"]]
                require(len(replies) == 1, f"{label}: no batch reply")
                return replies[0]

            reply = until(label, run.proc, response)
            require(reply.get("ok") is True, f"{label}: host refused the batch: {reply}")
            result = reply["result"]
            require(result.keys() == {"results", "revision"} and len(result["results"]) == len(expected)
                    and result["revision"] == current["revision"] + 1, f"{label}: unexpected batch result {result}")
            last = p
            return p, result["results"]

        return measured(label, action, ack)

    def painted(label, samples):
        def check(image):
            for point, color in samples:
                rgb = image.getpixel(point)
                require(match(rgb, color), f"{label}: at {point} got {rgb}, expected {color}")
            return dict(samples=samples)

        frame(run.window, run.receipt, f"multiselect-{label}", check, run.started)

    def note_pixels(scene, color="body", trailing=False):
        return [(run.point(rect, rect[2] - 8 if trailing else 8, rect[3] - 16), color)
                for rect in (scene[id][0] for id in members)]

    def replay(label, action, step, scene, samples):
        def finish():
            run.replay(action, step)
            persisted(label, scene)
            painted(label.replace(" ", "-"), samples)

        measured(label, lambda: run.act("key", "ctrl+z" if action == "undo" else "ctrl+shift+z"), finish)
        run.unchanged(label + " settles", current)

    start = run.point((100, 76), 0, 0)
    end = run.point((376, 224), 0, 0)

    def marquee(image):
        x, y = start
        line = [image.getpixel((i, py)) for py in range(y - 2, y + 3) for i in range(x + 8, x + 88)]
        require(all(max(rgb) - min(rgb) <= 2 for rgb in line) and sum(min(rgb) >= 32 for rgb in line) >= 40,
                "drag on empty canvas did not draw a neutral marquee edge")
        return dict(start=start, end=end)

    last = None
    run.mouse(start, "mousedown", 1)
    measured("marquee preview", lambda: run.mouse(end),
             lambda: frame(run.window, run.receipt, "multiselect-marquee", marquee, run.started))
    run.unchanged("marquee preview", current)
    resting("marquee_idle")
    measured("marquee release", lambda: run.act("mouseup", 1), lambda: rings("marquee-rings", original, *members))
    measured("shift removes", lambda: click(right, shift=True), lambda: rings("shift-off", original, MULTI_LEFT))
    measured("shift adds", lambda: click(right, shift=True), lambda: rings("shift-on", original, *members))

    def summary(image):
        require(scrimmed(run.window, image), "Enter did not open the selection summary")
        return dict(open=True)

    run.act("key", "Return")
    frame(run.window, run.receipt, "multiselect-inspector", summary, run.started)
    run.act("key", "Delete")
    run.unchanged("selection inspector is read-only", current)
    run.act("key", "Escape")
    rings("inspector-escape-keeps-selection", original, *members)

    click(left)
    rings("plain-click-replaces-selection", original, MULTI_LEFT)
    click(right, shift=True)
    rings("both-selected-before-escape", original, *members)
    run.act("key", "Escape")
    rings("escape-clears-multi-selection", original)
    run.mouse(start, "mousedown", 1, "mousemove", "--window", run.window.id, *end, "mouseup", 1)
    rings("reselect-with-marquee", original, *members)
    run.unchanged("marquee and Shift selection", current)

    delta = (40, 36)
    moved = translated_layout(original, members, delta)
    run.mouse(run.point(left, 22, 48), "mousedown", 1)
    measured("move preview", lambda: run.mouse(run.point(moved[MULTI_LEFT][0], 22, 48)),
             lambda: rings("move-preview", moved, *members))
    run.unchanged("move preview", current)
    resting("move_idle")
    move, _ = batch("batch move", lambda: run.act("mouseup", 1),
                    op("layout.translate", ids=sorted(members), dx=delta[0], dy=delta[1]))
    persisted("batch move", moved)
    rings("move-committed", moved, *members)
    replay("undo batch move", "undo", move, original, note_pixels(original))
    replay("redo batch move", "redo", move, moved, note_pixels(moved, trailing=True))

    left, right = (moved[id][0] for id in members)
    click(left)
    rings("left-selected-before-group", moved, MULTI_LEFT)
    click(right, shift=True)
    rings("members-before-group", moved, *members)
    props = dict(title="Group", members=sorted(members))
    group_step, results = batch("group", lambda: run.act("key", "ctrl+g"), op("object.create", type="group", props=props))
    group = results[0]["object"]["id"]
    group_rect = (136, 90, 352, 210)
    grouped = dict(moved)
    grouped[group] = (group_rect, "group", results[0]["object"]["props"])
    require(grouped[group][2]["title"] == "Group" and sorted(grouped[group][2]["members"]) == sorted(members),
            f"host did not create Group with both members: {results}")
    persisted("group", grouped)
    rings("group-selected", grouped, group)
    group_pixel = run.point(group_rect, 8, 40)
    replay("undo group", "undo", group_step, moved, [(group_pixel, "background")])
    replay("redo group", "redo", group_step, grouped, [(group_pixel, "group")])

    header = run.point(group_rect, 22, 16)
    run.mouse(header, "click", 1)
    click(left, shift=True)
    rings("group-and-member-selected", grouped, group, MULTI_LEFT)
    delta = (24, 24)
    deduped = translated_layout(grouped, (*members, group), delta)
    dedup, _ = batch("group and member move", lambda: run.drag(run.point(left, 22, 48), *delta),
                     op("layout.translate", ids=sorted((group, MULTI_LEFT)), dx=delta[0], dy=delta[1]))
    persisted("group and member move", deduped)
    painted("group-and-member-move-committed", note_pixels(deduped, trailing=True)
            + [(run.point(deduped[group][0], group_rect[2] - 8, 40), "group")])
    replay("undo group and member move", "undo", dedup, grouped, note_pixels(grouped) + [(group_pixel, "group")])

    run.mouse(header, "click", 1)
    rings("group-before-ungroup", grouped, group)
    ungroup, _ = batch("ungroup", lambda: run.act("key", "ctrl+shift+g"), op("object.delete", id=group))
    persisted("ungroup", moved)
    rings("former-members-selected", moved, *members)
    run.mouse(start, "click", 1)
    rings("empty-click-clears-selection", moved)
    run.unchanged("empty click", current)
    replay("undo ungroup", "undo", ungroup, grouped, [(group_pixel, "group")])
    replay("redo ungroup", "redo", ungroup, moved, [(group_pixel, "background")])

    click(left)
    click(right, shift=True)
    rings("notes-selected", moved, *members)
    delete, _ = batch("batch delete", lambda: run.act("key", "Delete"),
                      *(op("object.delete", id=id) for id in members))
    survivors = {id: row for id, row in moved.items() if id not in members}
    persisted("batch delete", survivors)
    empty_pixels = note_pixels(moved, color="background")
    painted("batch-delete-committed", empty_pixels)
    replay("undo batch delete", "undo", delete, moved, note_pixels(moved))
    replay("redo batch delete", "redo", delete, survivors, empty_pixels)
    click(terminal)
    rings("terminal-remains-after-batch", survivors, MULTI_TERMINAL)
    run.act("key", "BackSpace", "ctrl+BackSpace")
    terminal_delete = run.sent("object.delete")["params"]
    require(terminal_delete["id"] == MULTI_TERMINAL and terminal_delete["opening"] == current["opening"],
            f"the terminal delete was not scoped to the selection and opening: {terminal_delete}")
    after_terminal_delete = {id: row for id, row in survivors.items() if id != MULTI_TERMINAL}
    persisted("single terminal delete", after_terminal_delete)
    body = run.point(terminal, 5, terminal[3] - 14)
    painted("terminal-deleted", [(body, "background")])
    replay("undo terminal delete", "undo", terminal_delete, survivors, [(body, "body")])

    # A marquee over the members inside a group selects them alone; one across the group's header, or around all of it,
    # selects the group too.
    def sweep(label, a, b, *selected):
        def select():
            run.mouse(run.point(a, 0, 0), "mousedown", 1, "mousemove", "--window", run.window.id,
                      *run.point(b, 0, 0), "mouseup", 1)

        measured(label, select, lambda: rings(label.replace(" ", "-"), survivors, *selected))

    gx, gy, gw, gh = MULTI_GROUP_FRAME
    sweep("marquee inside a group", (gx + 10, gy + 40), (gx + gw - 10, gy + gh - 10), *MULTI_INNER)
    sweep("marquee across its header", (gx + 20, gy - 12), (gx + 60, gy + 12), MULTI_GROUP)
    sweep("marquee around the group", (gx - 10, gy - 10), (gx + gw + 10, gy + gh + 10), MULTI_GROUP, *MULTI_INNER)
    run.unchanged("marquees in and around a group", current)

    # A selected free arrow moves with the note it is selected with, in the preview and in one layout.translate, and
    # undo and redo move it back and forth with its ends.
    carrier = MULTI_CARRIER_FRAME
    sweep("marquee over a note and a free arrow", (700, 470), (600, 300), MULTI_CARRIER, MULTI_ARROW)
    delta = (-40, 30)
    carried = translated_layout(survivors, (MULTI_CARRIER, MULTI_ARROW), delta)
    rect, kind, props = carried[MULTI_ARROW]
    carried[MULTI_ARROW] = (rect, kind, dict(props, **{end: dict(point=[x + delta[0], y + delta[1]])
                                                        for end, (x, y) in zip(("from", "to"), MULTI_ARROW_POINTS)}))
    run.mouse(run.point(carrier, 22, 30), "mousedown", 1)
    measured("free arrow move preview", lambda: run.mouse(run.point(carried[MULTI_CARRIER][0], 22, 30)),
             lambda: rings("free-arrow-move-preview", carried, MULTI_CARRIER, MULTI_ARROW))
    run.unchanged("free arrow move preview", current)
    carry, _ = batch("free arrow move", lambda: run.act("mouseup", 1),
                     op("layout.translate", ids=sorted((MULTI_CARRIER, MULTI_ARROW)), dx=delta[0], dy=delta[1]))
    persisted("free arrow move", carried)
    rings("free-arrow-move-committed", carried, MULTI_CARRIER, MULTI_ARROW)
    at_rest = (run.point(carrier, carrier[2] - 8, carrier[3] - 16), "body")
    moved_body = (run.point(carried[MULTI_CARRIER][0], 8, carrier[3] - 16), "body")
    replay("undo free arrow move", "undo", carry, survivors, [at_rest])
    replay("redo free arrow move", "redo", carry, carried, [moved_body, (at_rest[0], "background")])


def prove_multiselect(box, viewer, easld, receipt, save):
    root = box.scratch / "multi-board"
    root.mkdir()
    board = seed(box.home, root, MULTI_CARDS)
    box.identities[board] = "<multi-board>"
    endpoint, proxy = (box.scratch / name for name in ("multi-host.sock", "multi.sock"))
    with ExitStack() as stack:
        stack.enter_context(box.daemon("multi-easld", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the multiselect board")
        display, env = software_display(box, stack)
        wire = LiveWire(proxy, endpoint).start(box, stack)
        with box.child("multi-viewer", viewer, "--socket", proxy, "--board", board, env=env) as (proc, _):
            run = CanvasEdits("socket", receipt, Window(box, display, proc), endpoint, board,
                              lambda: [p for _, kind, p in wire.records() if kind == "request"], section="multiselect")
            try:
                prove_multiselect_socket(run, wire)
                run.window.quit()
            finally:
                writes = run.detail["writes"] = run.writes()
                ids = {req["id"] for req in writes}
                run.detail["replies"] = [p for _, kind, p in wire.records() if kind == "reply" and p["id"] in ids]
                save()


DRAW_LEFT, DRAW_RIGHT, DRAW_TILE = "obj_draw_left", "obj_draw_right", "obj_draw_tile"
DRAW_LEFT_FRAME, DRAW_RIGHT_FRAME, DRAW_TILE_FRAME = (90, 80, 120, 96), (270, 96, 120, 96), (490, 80, 128, 112)
DRAW_CARDS = [
    card("obj_fit_origin", "note", (0, 0, 40, 40), 2, 1, title="Fit origin"),
    card("obj_fit_extent", "note", (760, 480, 40, 40), 2, 1, title="Fit extent"),
    *(card(id, "note", rect, 3, 1, title=title, markdown="")
      for id, rect, title in ((DRAW_LEFT, DRAW_LEFT_FRAME, "Keep selected"),
                              (DRAW_RIGHT, DRAW_RIGHT_FRAME, "Attach here"),
                              (DRAW_TILE, DRAW_TILE_FRAME, "Move me"))),
    card(MULTI_GROUP, "group", MULTI_GROUP_FRAME, 0, 1, title="Move together", members=list(MULTI_INNER), padding=24),
    *(card(id, "note", rect, 2, 1, title=f"Inner {id[-1].upper()}", markdown="")
      for id, rect in zip(MULTI_INNER, MULTI_INNER_FRAMES)),
    ask("obj_draw_ask", (660, 80, 128, 120), "Keep the drawing?", [("keep", "Keep it", None)], "keep"),
]


def prove_draw_tools_socket(run, wire, log):
    window = run.window
    current = run.snapshot()
    opening = current.get("opening")
    require(opening, "drawing fixture has no named opening")

    def layout(snapshot):
        return {row["id"]: (row["type"], row["frame"], row["props"]) for row in snapshot["objects"]}

    def advanced(label):
        def probe():
            after = run.snapshot()
            require(after["opening"] == opening and after["revision"] == current["revision"] + 1,
                    f"{label}: expected one revision after {current['revision']}, got {after['revision']}")
            return after

        after = until(label, run.proc, probe)
        loaded = f"board.get loaded board={run.board} revision={after['revision']} "
        until(label, run.proc, lambda: require(loaded in log.read_text(), f"viewer has not loaded {loaded}"))
        run.detail["checkpoints"][label] = dict(writes=run.count, revision=after["revision"])
        return after

    def show(label, check):
        return frame(window, run.receipt, f"draw-{label}", check, run.started)

    def pixels(label, *samples):
        def check(image):
            for point, color in samples:
                rgb = image.getpixel(point)
                require(match(rgb, color), f"{label}: at {point} got {rgb}, expected {color}")
            return dict(samples=samples)

        return show(label, check)

    hint_box = (0, window.canvas_height + 27, window.width, window.height)

    def ink_bounds(crop):
        background = Image.new("RGB", crop.size, crop.getpixel((0, 0)))
        bounds = ImageChops.difference(crop, background).getbbox()
        require(bounds, "footer hint line is blank")
        return bounds

    def capture_hint(label, check):
        def probe(image):
            crop = image.crop(hint_box)
            bounds = ink_bounds(crop)
            check(crop, bounds)
            return dict(hint_ink_bounds=bounds)

        return show(label, probe).crop(hint_box)

    def move_notice(label, disarm):
        armed_right = ink_bounds(move_hint)[2]

        def combined(crop, bounds):
            prefix = (0, 0, armed_right, crop.height)
            require(identical(crop.crop(prefix), move_hint.crop(prefix)) and bounds[2] > armed_right,
                    f"{label}: expected the Move hint followed by an edit notice")

        armed = capture_hint(f"{label}-while-armed", combined)
        run.act("key", disarm)

        def notice_only(crop, bounds):
            # The added ink is the same notice, shifted right by the hint and separator.
            separator = ink_bounds(armed)[2] - armed_right - (bounds[2] - bounds[0])
            require(0 < separator <= 24 and not identical(crop, armed) and not identical(crop, select_hint),
                    f"{label}: {disarm} should leave just the edit notice in Select")

        capture_hint(f"{label}-after-{disarm}", notice_only)

    def point(world):
        return run.point(world, 0, 0)

    def gesture(start, end):
        run.mouse(point(start), "mousedown", 1)
        run.mouse(point(end))

    def shape_preview(label, rect, ellipse=False):
        x, y, w, h = rect
        corner, middle, edge = point((x + 4, y + 4)), point((x + w // 2, y + h // 2)), point((x + w // 2, y))

        def check(image):
            box = (*point((x - 2, y - 2)), *point((x + w + 2, y + h + 2)))
            fill, stroke = max(image.getpixel(middle)), peak(image, edge)
            require(COLORS["background"][0] + 2 < fill < stroke and stroke >= 48,
                    f"{label}: no filled preview with a visible edge: {fill=}, {stroke=}")
            require(tinted(image, box) == 0, f"{label}: preview is not neutral")
            require(match(image.getpixel(corner), "background") == ellipse,
                    f"{label}: preview does not have the expected corner")
            return dict(fill=fill, stroke=stroke, neutral=True)

        return show(label, check)

    history = []

    def placed_props(actual, expected):
        if actual.keys() != expected.keys():
            return False
        for key, value in expected.items():
            if key in ("from", "to") and "point" in value:
                point = actual[key].get("point")
                if actual[key].keys() != {"point"} or len(point) != 2 or any(
                        abs(a - b) >= 0.05 for a, b in zip(point, value["point"])):
                    return False
            elif actual[key] != value:
                return False
        return True

    def create(label, kind, rect, props, release=("mouseup", 1)):
        nonlocal current
        before = layout(current)
        run.act(*release)
        request = run.sent("object.create")
        params = request["params"]
        require(set(params) == {"board", "opening", "viewer", "step", "type", "props", "frame"}
                and params["board"] == run.board and params["opening"] == opening and params["type"] == kind
                and placed_props(params["props"], props) and near_frame(params["frame"], rect),
                f"{label}: wrong create request: {request}")
        require(isinstance(params["viewer"], str) and params["viewer"]
                and type(params["step"]) is int and params["step"] > 0
                and (not history or (params["viewer"] == history[-1][1]["viewer"]
                                     and params["step"] > history[-1][1]["step"])),
                f"{label}: invalid viewer history step: {request}")
        current = advanced(label)
        after = layout(current)
        fresh = after.keys() - before.keys()
        require(len(fresh) == 1, f"{label}: host holds {len(fresh)} new objects instead of one")
        (id,) = fresh
        held_kind, held_rect, held_props = after[id]
        require(held_kind == kind and near_frame(held_rect, rect) and held_props == params["props"]
                and (kind == "arrow" or held_rect == params["frame"])
                and {i: row for i, row in after.items() if i != id} == before,
                f"{label}: wrong object or unrelated change on the host: {after[id]}")
        history.append((label, params, before, after))
        return id

    select_hint = run.look("draw-ready", DRAW_LEFT_FRAME, selected=False, stale=False).crop(hint_box)
    run.act("key", "o")
    ellipse_hint = capture_hint("ellipse-hint-before-edits", lambda crop, _: require(
        not identical(crop, select_hint), "Ellipse did not arm"))
    run.act("key", "m")
    move_hint = capture_hint("move-hint-before-edits", lambda crop, _: require(
        not identical(crop, select_hint) and not identical(crop, ellipse_hint), "Move did not arm"))
    rect, ellipse, text = (120, 234, 108, 70), (610, 365, 100, 80), (460, 202, 172, 46)
    run.act("key", "r")
    run.started = time.monotonic()
    window.drag(point((120, 234)), point((168, 260)))
    run.look("draw-space-pans-with-rectangle-armed", translated(DRAW_LEFT_FRAME, (48, 26)), selected=False)
    run.act("key", "Home")
    run.look("draw-fit-restored", DRAW_LEFT_FRAME, selected=False)
    run.unchanged("Space pans instead of drawing", current)
    for end, label in (((122, 235), "under four pixels"), ((150, 241), "under eight world units on one axis")):
        gesture(rect[:2], end)
        run.act("mouseup", 1)
        run.unchanged(label, current)
    gesture((228, 304), rect[:2])
    shape_preview("rectangle-before-escape", rect)
    run.unchanged("rectangle preview", current)
    run.act("key", "Escape", "mouseup", 1)
    pixels("rectangle-cancelled", (point((174, 269)), "background"))
    run.unchanged("escape during rectangle", current)
    run.act("key", "r")
    gesture((228, 304), rect[:2])
    rectangle = create("rectangle", "shape", rect, dict(kind="rect", color="grey", fill="semi"))
    run.look("draw-rectangle-selected", rect)
    capture_hint("rectangle-created-notice", lambda crop, _: require(
        not identical(crop, select_hint) and not identical(crop, ellipse_hint), "drawing notice did not show"))

    run.act("key", "o")
    capture_hint("ellipse-hint-after-drawing", lambda crop, _: require(
        identical(crop, ellipse_hint), "stale edit notice survived arming Ellipse"))
    gesture(ellipse[:2], (710, 445))
    shape_preview("ellipse-preview", ellipse, ellipse=True)
    run.unchanged("ellipse preview", current)
    ellipse_id = create("ellipse", "shape", ellipse, dict(kind="ellipse", color="grey", fill="semi"))

    def editor(label, open=True):
        def check(image):
            require(scrimmed(window, image) == open, f"{label}: editor open expected {open}")
            return dict(editor=open)

        show(label, check)

    run.act("key", "t")
    run.mouse(point(text[:2]), "click", 1)
    editor("empty-text-editor")
    run.act("key", "Escape")
    editor("empty-text-cancelled", open=False)
    run.unchanged("escape from empty text", current)

    run.act("keydown", "t")
    try:
        run.mouse(point(text[:2]), "click", 1)
        editor("held-t-opens-editor")
        time.sleep(HOLD_S)
    finally:
        run.act("keyup", "t")
    run.act("key", "ctrl+Return")
    run.unchanged("saving after held t writes nothing", current)
    editor("held-t-empty-save-closes-editor", open=False)

    run.act("key", "t")
    gesture(text[:2], (632, 248))
    pixels("text-box-preview", (point((545, 202)), "outline"), (point((545, 225)), "background"))
    run.unchanged("text box preview", current)
    run.act("mouseup", 1)
    editor("text-editor")
    message = "Draw a room"
    run.act("type", "--delay", 25, message)
    run.unchanged("typed text stays local", current)
    create("text", "shape", text, dict(kind="text", color="grey", text=message), ("key", "ctrl+Return"))
    run.look("draw-text-selected", text)

    def arrow_preview(mid):
        def check(image):
            x, y = point(mid)
            require(peak(image, (x, y)) >= 48 and tinted(image, (x - 3, y - 3, x + 4, y + 4)) == 0,
                    "arrow preview did not paint a neutral shaft")
            return dict(shaft=(x, y), neutral=True)

        return check

    for label, start, end, source, target, bounds, mid in (
        ("free arrow", (460, 370), (540, 438), {"point": [460, 370]}, {"point": [540, 438]},
         (460, 370, 80, 68), (500, 404)),
        ("bound arrow", (150, 128), (330, 152), {"object": DRAW_LEFT}, {"object": DRAW_RIGHT},
         (216, 136, 48, 0), (240, 136)),
        ("mixed arrow", (432, 142), (330, 152), {"point": [432, 142]}, {"object": DRAW_RIGHT},
         (396, 142, 36, 0), (414, 142)),
        ("shape arrow", (750, 405), (660, 405), {"point": [750, 405]}, {"object": ellipse_id},
         (716, 405, 34, 0), (733, 405)),
    ):
        run.act("key", "a")
        gesture(start, end)
        show(label.replace(" ", "-") + "-preview", arrow_preview(mid))
        run.unchanged(label + " preview", current)
        create(label, "arrow", bounds, {"from": source, "to": target, "route": "straight", "color": "grey"})

    run.act("key", "v")
    for action, steps, key, index in (("undo", reversed(history), "ctrl+z", 2),
                                       ("redo", history, "ctrl+shift+z", 3)):
        for entry in steps:
            label = f"{action} {entry[0]}"
            run.act("key", key)
            run.replay(action, entry[1])
            current = advanced(label)
            require(layout(current) == entry[index], f"{label}: host did not restore the exact layout")

    run.mouse(run.point(DRAW_LEFT_FRAME, 35, 55), "click", 1)
    run.look("draw-select-left", DRAW_LEFT_FRAME)
    for label, id, old, offset, delta, color, members in (
        ("tile", DRAW_TILE, DRAW_TILE_FRAME, (28, 52), (34, 30), "body", {}),
        ("group body", MULTI_GROUP, MULTI_GROUP_FRAME, (12, 64), (32, 25), "group",
         dict(zip(MULTI_INNER, MULTI_INNER_FRAMES))),
        ("shape", rectangle, rect, (34, 30), (58, 20), "panel", {}),
    ):
        moved = translated(old, delta)
        x, y = (a + b for a, b in zip(old[:2], offset))
        run.act("key", "m")
        gesture((x, y), (x + delta[0], y + delta[1]))
        sample = (run.point(moved, moved[2] - 10, moved[3] - 12), color)
        member_samples = [(run.point(translated(r, delta), r[2] - 12, r[3] - 12), "body")
                          for r in members.values()]
        pixels(f"move-{id}-preview", sample, *member_samples)
        run.look(f"draw-move-{id}-keeps-selection", DRAW_LEFT_FRAME)
        run.unchanged(f"move {label} preview", current)
        run.act("mouseup", 1)
        step = run.update(current, id, moved)["params"]
        before = layout(current)
        expected = {id: moved, **{k: translated(r, delta) for k, r in members.items()}}
        current = advanced(f"move {label}")
        after = layout(current)
        require(after.keys() == before.keys() and all(
            after[k][0] == kind and after[k][2] == props
            and (near_frame(after[k][1], expected[k]) if k in expected else after[k][1] == rect_before)
            for k, (kind, rect_before, props) in before.items()), f"move {label}: wrong host layout")
        run.look(f"draw-move-{id}-committed", DRAW_LEFT_FRAME)
        pixels(f"move-{id}-committed-position", sample, *member_samples,
               (run.point(old, 10, old[3] - 12), "background"))
        if id == DRAW_TILE:
            move_notice("move-finished", "Escape")
            run.look("draw-move-finished-in-select", DRAW_LEFT_FRAME, knobs=True)
        if members:
            for direction, key, want in (("undo", "ctrl+z", before), ("redo", "ctrl+shift+z", after)):
                run.act("key", key)
                run.replay(direction, step)
                current = advanced(f"{direction} move {label}")
                require(layout(current) == want, f"{direction} move {label}: wrong host layout")

    for key in ("Escape", "v"):
        run.act("key", "m")
        x, y, w, _ = moved
        gesture((x + 30, y + 30), (x + 130, y - 16))
        sample = point((x + w + 36, y - 16))
        pixels(f"move-before-{key}", (sample, "panel"))
        run.act("key", key, "mouseup", 1)
        pixels(f"move-cancelled-by-{key}", (sample, "background"))
        run.look(f"draw-move-{key}-keeps-selection", DRAW_LEFT_FRAME)
        run.unchanged(f"move cancelled with {key}", current)

    x, y, w, h = DRAW_RIGHT_FRAME
    delta = (44, 40)
    refused_frame = translated(DRAW_RIGHT_FRAME, delta)
    agent_frame = (x, y + 8, w, h)
    wire.mute_events(True)
    try:
        rpc(run.endpoint, "object.update", board=run.board, id=DRAW_RIGHT, frame=dict(zip("xywh", agent_frame)))
        agent_snapshot = run.snapshot()
        run.act("key", "m")
        gesture((x + 30, y + 50), (x + 30 + delta[0], y + 50 + delta[1]))
        rejected_spot = run.point(refused_frame, w - 10, h - 12)
        pixels("refused-move-preview", (rejected_spot, "body"))
        trace_start = len(wire.records())
        run.act("mouseup", 1)
        refused = run.update(current, DRAW_RIGHT, refused_frame)

        def conflict():
            replies = [p for _, kind, p in wire.records()[trace_start:] if kind == "reply" and p["id"] == refused["id"]]
            require(replies and replies[0].get("ok") is False and replies[0]["error"]["code"] == "conflict",
                    f"expected a stale Move refusal, got {replies}")
            return dict(replies[0]["error"])

        run.detail["refused_move"] = until("stale Move refused", run.proc, conflict)
        current = advanced("refused move refreshed the agent's edit")
        run.unchanged("host kept the agent's position after refusing Move", agent_snapshot)
    finally:
        wire.mute_events(False)
    run.mouse(run.point(agent_frame, 30, 50), "click", 1)
    run.look("draw-refused-move-still-armed", DRAW_LEFT_FRAME)
    pixels("refused-move-refreshed", (rejected_spot, "background"),
           (run.point(agent_frame, w - 10, h - 12), "body"))
    move_notice("refused-move", "v")
    run.mouse(run.point(agent_frame, 30, 50), "click", 1)
    run.look("draw-refused-move-disarmed", agent_frame, knobs=True)
    run.detail["refused_move"]["notice_visible_while_armed"] = True
    run.unchanged("refusal notice survives disarming Move", current)

    drawer = Answering(run.receipt, "draw-ask", window, run.proc, run.endpoint, run.board, run.requests)
    drawer.keys("h")
    drawer.look("drawer-open", 1)
    drawer.keys("a")
    drawer.look("a-composes-answer", 1, picked=0)
    drawer.keys("Escape")
    drawer.look("escape-drops-answer", 1, picked=-1)
    drawer.keys("h")
    run.unchanged("drawer A writes nothing", current)

    run.act("key", "t")
    run.mouse(point(text[:2]), "click", 1)
    editor("text-before-disconnect")
    run.act("type", "--delay", 25, "Discard this")
    run.unchanged("offline draft still local", current)
    run.started = time.monotonic()
    wire.disconnect()
    show("disconnected", lambda image: footer(window, image, stale=True))
    editor("text-discarded-on-disconnect", open=False)
    run.unchanged("offline before retry", current)
    run.act("key", "o")
    gesture((610, 290), (706, 344))
    run.act("mouseup", 1)
    pixels("no-ellipse-while-disconnected", (point((680, 328)), "background"))
    run.unchanged("cannot draw while disconnected", current)
    require({n for n, kind, _ in wire.records() if kind == "request"} == {1}, "viewer retried by itself")
    run.act("key", "r")
    show("retried", lambda image: footer(window, image))
    gesture((640, 290), (712, 344))

    def retry_marquee(image):
        require(peak(image, point((676, 290))) >= 150, "Retry armed Rectangle instead of leaving the Select marquee")
        return dict(select_marquee=True)

    show("retry-drag-marquee-not-rectangle", retry_marquee)
    run.act("mouseup", 1)
    run.unchanged("r retries rather than drawing", current)
    retried = [(n, p["method"]) for n, kind, p in wire.records() if n > 1 and kind == "request"]
    require(retried == [(2, "events.subscribe"), (2, "board.get")], f"wrong traffic on retry: {retried}")

    rect = (640, 290, 72, 54)
    run.act("key", "r")
    gesture(rect[:2], (712, 344))
    shape_preview("rectangle-before-close", rect)
    rpc(run.endpoint, "board.close", board=run.board)
    show("host-closed", lambda image: footer(window, image, stale=True))
    pixels("host-closed-preview-gone-before-mouseup", (point((680, 321)), "background"))
    run.act("mouseup", 1, "key", "r")
    gesture(rect[:2], (712, 344))
    run.act("mouseup", 1)
    pixels("closed-board-has-no-drawing", (point((680, 321)), "background"))
    run.unchanged("closure cancels a preview and blocks drawing")
    rpc(run.endpoint, "board.open", root=current["root"])
    show("host-reopened", lambda image: footer(window, image))
    reopened = run.snapshot()
    require(reopened["opening"] != opening and layout(reopened) == layout(current),
            "closing and reopening changed the board")

    other = Path(current["root"]).parent / "draw-other"
    other.mkdir()
    other_board = rpc(run.endpoint, "board.open", root=str(other))["board"]
    run.act("key", "r")
    gesture(rect[:2], (712, 344))
    shape_preview("rectangle-before-switch", rect)
    run.act("key", "b")
    run.act("type", "--delay", 20, other.name)
    run.act("key", "Return")
    until("switch with a drawing in progress", run.proc,
          lambda: require(f"board.get loaded board={other_board} " in log.read_text(), "other board not loaded"))
    run.act("mouseup", 1)
    run.unchanged("switch cancels a preview", reopened)
    require(not rpc(run.endpoint, "board.get", board=other_board)["objects"], "switch drew on the other board")


def prove_draw_tools(box, viewer, easld, receipt, save):
    root = box.scratch / "draw-board"
    root.mkdir()
    board = seed(box.home, root, DRAW_CARDS)
    box.identities[board] = "<draw-board>"
    endpoint, proxy = (box.scratch / name for name in ("draw-host.sock", "draw.sock"))
    with ExitStack() as stack:
        stack.enter_context(box.daemon("draw-easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the drawing fixture")
        display, env = software_display(box, stack)
        wire = LiveWire(proxy, endpoint).start(box, stack)
        with box.child("draw-viewer", viewer, "--socket", proxy, "--board", board, env=env) as (proc, log):
            run = CanvasEdits("socket", receipt, Window(box, display, proc), endpoint, board,
                              lambda: [p for _, kind, p in wire.records() if kind == "request"], section="draw_tools")
            try:
                prove_draw_tools_socket(run, wire, log)
                run.window.quit()
            finally:
                writes = run.detail["writes"] = run.writes()
                ids = {req["id"] for req in writes}
                run.detail["replies"] = [p for _, kind, p in wire.records() if kind == "reply" and p["id"] in ids]
                save()

        captured = box.scratch / "draw-reply.ndjson"
        captured.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=run.snapshot())) + "\n",
                            encoding="utf-8")
        with box.child("draw-capture", viewer, "--reply", captured, "--board", board, env=env) as (proc, _):
            window = Window(box, display, proc)
            saved = CanvasEdits("capture", receipt, window, endpoint, board, list, section="draw_tools")
            before = saved.snapshot()
            saved.look("read-only-ready", DRAW_LEFT_FRAME, selected=False)
            start, end = (saved.point(p, 0, 0) for p in ((630, 290), (710, 344)))
            canvas_box = (0, 0, window.width, window.canvas_height)
            hint_box = (0, window.canvas_height + 23, window.width, window.height)
            original = window.capture().crop(hint_box)

            saved.act("key", "m")
            saved.mouse(saved.point(DRAW_LEFT_FRAME, 30, 50), "mousedown", 1)
            selected = saved.look("read-only-select-before-move", DRAW_LEFT_FRAME)
            saved.mouse(end)
            time.sleep(SETTLE_S)

            def no_move(image):
                require(identical(image.crop(canvas_box), selected.crop(canvas_box))
                        and identical(image.crop(hint_box), original),
                        "read-only Move drag changed the canvas or armed Move")
                return dict(read_only=True, preview=False)

            frame(window, receipt, "draw-capture-m-held", no_move, saved.started)
            saved.act("mouseup", 1, "key", "Escape")
            still = saved.look("read-only-move-left-tile-in-place", DRAW_LEFT_FRAME, selected=False).crop(canvas_box)

            def marquee(image):
                require(peak(image, ((start[0] + end[0]) // 2, start[1])) >= 150,
                        "missing normal Select marquee")
                return dict(select_marquee=True)

            saved.mouse(start, "mousedown", 1)
            saved.mouse(end)
            control = frame(window, receipt, "draw-capture-select-marquee", marquee, saved.started).crop(canvas_box)
            saved.act("mouseup", 1)

            def no_tool(image):
                require(identical(image.crop(hint_box), original) and not scrimmed(window, image),
                        "read-only window armed a drawing tool or opened the editor")
                return dict(read_only=True)

            def no_drawing(image):
                require(identical(image.crop(canvas_box), control), "read-only drag drew more than a Select marquee")
                return dict(no_tool(image), preview=False)

            def no_preview(image):
                require(identical(image.crop(canvas_box), still), "a preview stayed after a read-only drag")
                return no_tool(image)

            frame(window, receipt, "draw-capture-select-released", no_preview, saved.started)
            for key in ("r", "o", "t", "a", "ctrl+t"):
                saved.act("key", key)
                saved.mouse(start, "mousedown", 1)
                saved.mouse(end)
                frame(window, receipt, f"draw-capture-{key}-held", no_drawing, saved.started)
                saved.act("mouseup", 1)
                frame(window, receipt, f"draw-capture-{key}", no_preview, saved.started)
            saved.unchanged("read-only drags write nothing", before)
            saved.look("read-only-no-editor", DRAW_LEFT_FRAME, selected=False)
            window.quit()
            save()


TERMINAL_TEXT = "qbv_EASL_LIVE_TERM_OK"
TERMINAL_REFERENCE = (43, 84, 133)
TERMINAL_OUTPUT = (82, 45, 127)
TERMINAL_PROMPT = (38, 86, 62)


def terminal_fixture(box):
    rc, shell = box.home / "terminal.rc", box.home / "proof-shell"
    colors = [";".join(map(str, rgb)) for rgb in (TERMINAL_REFERENCE, TERMINAL_OUTPUT, TERMINAL_PROMPT)]
    rc.write_text(rf"""stty -echo
printf '\033[?25l'
paint() {{
    printf '\033[48;2;%sm\033[38;2;255;230;0m%s\033[0m' "$1" "$2"
}}
PS1=$(paint '{colors[2]}' 'EASL READY')
reference() {{
    printf '\033[H\033[2J'
    paint '{colors[0]}' '{TERMINAL_TEXT}'
    printf '\n'
}}
echo() {{
    [ "$#" = 1 ] || return 1
    result="$1"
    printf '\033[H\033[2J'
    paint '{colors[1]}' "$result"
    printf '\n'
    command echo "$result" > live-output
}}
fill() {{
    set -- $(stty size)
    n=$(( $1 + 4 ))
    while [ "$n" -gt 0 ]; do
        printf 'Terminal history line %s\n' "$n"
        n=$(( n - 1 ))
    done
}}
""", encoding="utf-8")
    shell.write_text(f"#!/bin/sh\nexport ENV={shlex.quote(str(rc))}\nexec /bin/sh -i\n", encoding="utf-8")
    shell.chmod(0o700)
    return shell


@contextmanager
def terminal_damage(window, *, crop=None):
    x11, damage = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXdamage.so.1")
    ptr, number, xid = ctypes.c_void_p, ctypes.c_int, ctypes.c_ulong
    for lib, name, args, result in (
        (x11, "XOpenDisplay", (ctypes.c_char_p,), ptr),
        (x11, "XCloseDisplay", (ptr,), number),
        (x11, "XSync", (ptr, number), number),
        (x11, "XPending", (ptr,), number),
        (x11, "XNextEvent", (ptr, ptr), number),
        (damage, "XDamageQueryExtension", (ptr, ptr, ptr), number),
        (damage, "XDamageQueryVersion", (ptr, ptr, ptr), number),
        (damage, "XDamageCreate", (ptr, xid, number), xid),
    ):
        fn = getattr(lib, name)
        fn.argtypes, fn.restype = args, result

    # Xlib reads the authorization cookie on open; all display subprocesses use their own env.
    with interrupts:
        old = os.environ.get("XAUTHORITY")
        os.environ["XAUTHORITY"] = window.env["XAUTHORITY"]
        try:
            display = x11.XOpenDisplay(window.env["DISPLAY"].encode())
        finally:
            if old is None:
                del os.environ["XAUTHORITY"]
            else:
                os.environ["XAUTHORITY"] = old
    require(display, "cannot open the private X11 display for redraw observation")
    try:
        kind, error = number(), number()
        require(damage.XDamageQueryExtension(display, ctypes.byref(kind), ctypes.byref(error)),
                "the private X11 display lacks XDamage")
        major, minor = number(), number()
        require(damage.XDamageQueryVersion(display, ctypes.byref(major), ctypes.byref(minor)),
                "could not negotiate XDamage")
        damage.XDamageCreate(display, int(window.id), 0)
        event = (ctypes.c_long * 24)()
        event_type = number.from_buffer(event)

        def drain():
            x11.XSync(display, 0)
            count = 0
            while x11.XPending(display):
                x11.XNextEvent(display, event)
                count += event_type.value == kind.value
            return count

        if crop is None:
            yield drain
        else:
            class XImage(ctypes.Structure):
                _fields_ = [("width", number), ("height", number), ("xoffset", number), ("format", number),
                            ("data", ptr), ("byte_order", number), ("bitmap_unit", number),
                            ("bitmap_bit_order", number), ("bitmap_pad", number), ("depth", number),
                            ("stride", number), ("bits_per_pixel", number),
                            ("red", xid), ("green", xid), ("blue", xid)]

            x11.XGetImage.argtypes = (ptr, xid, number, number, number, number, xid, number)
            x11.XGetImage.restype = ctypes.POINTER(XImage)
            x11.XDestroyImage.argtypes, x11.XDestroyImage.restype = (ctypes.POINTER(XImage),), number
            left, top, right, bottom = crop
            size = (right - left, bottom - top)

            def capture():
                raw = x11.XGetImage(display, int(window.id), left, top, *size, xid(-1), 2)
                require(raw, "could not sample damaged X11 code body")
                try:
                    image = raw.contents
                    layout = (image.bits_per_pixel, image.byte_order, image.red, image.green, image.blue)
                    require(image.depth in (24, 32) and layout == (32, 0, 0xff0000, 0xff00, 0xff),
                            f"unexpected private Xvfb pixel format: depth {image.depth}, layout {layout}")
                    return Image.frombytes("RGB", size, ctypes.string_at(image.data, image.stride * size[1]),
                                           "raw", "BGRX", image.stride, 1)
                finally:
                    x11.XDestroyImage(raw)

            yield drain, capture
    finally:
        x11.XCloseDisplay(display)


def terminal_glyphs(image, crop, color, zoom=1):
    body = image.crop(crop)
    distance = ImageChops.difference(body, Image.new("RGB", body.size, color)).convert("L")
    band = distance.point(lambda v: 255 if v <= 2 else 0).getbbox()
    require(band and band[2] - band[0] >= 60 * zoom and 10 * zoom <= band[3] - band[1] <= 22 * zoom,
            f"missing colored PTY line {color}; found {band}")
    r, g, b = body.crop(band).split()
    glyphs = ImageChops.multiply(ImageChops.multiply(r.point(lambda v: 255 if v > 160 else 0),
                                                    g.point(lambda v: 255 if v > 130 else 0)),
                                 b.point(lambda v: 255 if v < 100 else 0))
    bounds = glyphs.getbbox()
    require(bounds and glyphs.histogram()[255] >= 50 * zoom**2, f"PTY line {color} has no rendered text")
    return glyphs.crop(bounds)


def terminal_children(proc, zmx, session):
    pids = set()
    for task in Path(f"/proc/{proc.pid}/task").iterdir():
        try:
            children = (task / "children").read_text().split()
        except FileNotFoundError:
            continue
        for pid in children:
            child = Path("/proc") / pid
            try:
                if (child / "exe").readlink() == zmx and session.encode() in (child / "cmdline").read_bytes().split(b"\0"):
                    pids.add(int(pid))
            except FileNotFoundError:
                continue
    require(len(pids) == 1, f"expected one viewer zmx child for {session}, got {sorted(pids)}")
    return pids


@contextmanager
def owned_terminal_board(box, easld, detail, save, *, zmx, split_socket=False):
    require(zmx.is_file() and os.access(zmx, os.X_OK), f"zmx is not executable: {zmx}")
    socket_dir = box.scratch / "socket" if split_socket else box.home
    socket_dir.mkdir(mode=0o700, exist_ok=True)
    endpoint, namespace = socket_dir / "easl.sock", box.home / "zmx"
    namespace.mkdir(mode=0o700)
    zmx_env = dict(box.env, ZMX_DIR=str(namespace))
    shell = terminal_fixture(box)
    board = seed(box.home, box.cwd, [])
    box.identities[board] = "<terminal-board>"

    def sessions():
        listed = box.run(zmx, "list", env=zmx_env, check=True, text=True)
        rows = [dict(field.split("=", 1) for field in line.lstrip(" *→").split("\t") if "=" in field)
                for line in (listed.stdout + listed.stderr).splitlines()]
        return {row["name"]: row for row in rows if row.get("name", "").startswith("canvas-")}

    def cleanup(daemon):
        with interrupts:
            box.stop(daemon)
            names = [p.name for p in namespace.glob("canvas-*") if p.is_socket()]
            for name in sorted(names):
                box.run(zmx, "kill", name, "--force", env=zmx_env)
            remaining = sessions()
            detail.update(daemon_reaped=daemon.returncode is not None, private_sessions_remaining=sorted(remaining))
            save()
            require(not remaining, f"private zmx sessions survived cleanup: {sorted(remaining)}")

    with ExitStack() as stack:
        with interrupts:
            daemon, log = stack.enter_context(box.child(
                "terminal-easld", easld, "--home", box.home, "--socket", endpoint, "--own-terminals", "--zmx", zmx,
                env=dict(zmx_env, EASL_HOME=str(box.home), SHELL=str(shell))))
            stack.callback(cleanup, daemon)

        def serving():
            require(endpoint.is_socket() and "easld: serving " in log.read_text(), "daemon socket not ready")

        until("terminal daemon startup", daemon, serving)
        require(rpc(endpoint, "board.open", root=str(box.cwd))["board"] == board, "wrong private board")
        require(rpc(endpoint, "board.get", board=board).get("opening"), "owned terminal fixture has no named board opening")
        require(not sessions(), "the private zmx namespace was not empty at startup")
        yield daemon, endpoint, board, namespace, sessions


def owned_terminal_pid(sessions, home, board, id, clients):
    row = sessions.get(f"canvas-{id}", {})
    require(row.get("clients") == str(clients) and not row.get("ended"), f"wrong live zmx clients: {row}")
    home_label = re.sub(rb"[^A-Za-z0-9._-]", b"_", os.fsencode(home)).decode()
    for key, value in (("home", home_label), ("tile", id), ("board", board)):
        require(row.get(f"canvas.{key}") == value, f"wrong zmx {key} ownership")
    return int(row["pid"])


def prove_terminal(box, viewer, easld, receipt, save, *, zmx):
    detail = receipt["terminal"]
    root = box.cwd
    bin_dir = box.home / ".local" / "bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)

    def snapshot():
        return rpc(endpoint, "board.get", board=board)

    def launch(stack, name, *args):
        proc, log = stack.enter_context(box.child(name, viewer, *args, "--board", board, env=env))
        return Window(box, display, proc), log

    def mouse(window, x, y, *args):
        window.xdo("mousemove", "--window", window.id, round(x), round(y), *args)

    def command(window, text):
        window.xdo("type", "--clearmodifiers", text)
        window.xdo("key", "Return")

    def no_children(pids):
        require(not any(Path(f"/proc/{pid}").exists() for pid in pids), f"viewer attach not reaped: {sorted(pids)}")

    with owned_terminal_board(box, easld, detail, save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, sessions = host
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace))

        with ExitStack() as live:
            wire = LiveWire(box.home / "viewer.sock", endpoint).start(box, live)
            window, viewer_log = launch(live, "terminal-viewer", "--socket", wire.path)
            proc = window.process

            def ready():
                require("board.get loaded " in viewer_log.read_text(), "viewer did not load the empty board")

            until("empty live board", proc, ready)
            frame(window, receipt, "terminal-empty", lambda image: footer(window, image), time.monotonic())
            started = time.monotonic()
            window.xdo("key", "ctrl+t")

            def created():
                objects = snapshot()["objects"]
                require(len(objects) == 1 and objects[0]["type"] == "terminal", "New Terminal did not create a terminal")
                return objects[0]

            try:
                tile = until("terminal created", proc, created)
            finally:
                detail["create_wire"] = [
                    data for _, kind, data in wire.records()
                    if kind in ("request", "reply") and data.get("id") == "easl-viewer-edit"
                ]
                save()
            id, first_frame = tile["id"], tile["frame"]
            session = f"canvas-{id}"
            x, y, w, h = (first_frame[k] for k in "xywh")
            require(abs(x + w / 2 - window.width / 2) <= 2 and abs(y + h / 2 - window.canvas_height / 2) <= 2,
                    f"terminal did not open at the center of the empty canvas: {first_frame}")
            box.identities[id] = "<terminal-tile>"

            def attached(clients):
                return owned_terminal_pid(sessions(), box.home, board, id, clients)

            pid = until("owned zmx attach", proc, lambda: attached(1))
            pids = until("viewer attach child", proc, lambda: terminal_children(proc, zmx, session))
            detail.update(created_frame=first_frame, clients_attached=1, viewer_pid=proc.pid,
                          attach_pids=sorted(pids), session_pid=pid)
            before = snapshot()
            crop = tuple(map(round, (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)))
            frame(window, receipt, "terminal-ready",
                  lambda image: dict(prompt_pixels=terminal_glyphs(
                      image, crop, TERMINAL_PROMPT).histogram()[255]), started)
            body = (x + w / 2, y + h / 2)
            mouse(window, *body, "click", 1)
            command(window, "reference")
            reference = None

            def reference_line(image):
                nonlocal reference
                reference = terminal_glyphs(image, crop, TERMINAL_REFERENCE)
                return dict(reference_pixels=reference.histogram()[255])

            reference_image = frame(window, receipt, "terminal-reference", reference_line, started)
            footer_crop = (0, window.canvas_height, window.width, window.height)

            def output_line(image):
                glyphs = terminal_glyphs(image, crop, TERMINAL_OUTPUT)
                require(glyphs.size == reference.size, f"PTY output glyph bounds {glyphs.size} != {reference.size}")
                same = ImageChops.multiply(glyphs, reference).histogram()[255]
                union = ImageChops.lighter(glyphs, reference).histogram()[255]
                require(same / union >= .94, f"PTY output differs from reference glyphs: {same}/{union} pixels")
                require(not scrimmed(window, image), "a terminal key opened a modal")
                require(identical(image.crop(footer_crop), reference_image.crop(footer_crop)),
                        "a terminal key changed the canvas shortcuts")
                return dict(text=TERMINAL_TEXT, matching_glyph_pixels=same, union_glyph_pixels=union)

            with terminal_damage(window) as damages:
                damages()
                command(window, "echo qbv_EASL_LIVE_TERM_OK; : m")
                frame(window, receipt, "terminal-command-output", output_line, started)
                require(damages() > 0, "XDamage did not see the live render")
                require((root / "live-output").read_text().splitlines() == [TERMINAL_TEXT],
                        "the real shell did not return the standalone command result")
                require(snapshot() == before, "typing while focused changed the board")
                save()

                command(window, "fill")

                def bottom(image):
                    terminal_glyphs(image, crop, TERMINAL_PROMPT)
                    try:
                        terminal_glyphs(image, crop, TERMINAL_OUTPUT)
                    except AssertionError:
                        return dict(prompt="EASL READY", command_in_history=True)
                    raise AssertionError("the command result is still in the live viewport")

                bottom_image = frame(window, receipt, "terminal-settled-prompt", bottom, started)
                time.sleep(SETTLE_S)
                damages()
                sample = idle(proc.pid, seconds=1.2)
                sample.update(seconds=1.2, damage_rectangles=damages())
                detail["idle"] = sample
                require(sample["cpu_ms"] <= 35 and sample["damage_rectangles"] == 0,
                        f"settled attached prompt spun: {sample}")

            def canvas_outside(image):
                canvas = image.crop((0, 0, window.width, window.canvas_height))
                canvas.paste((0, 0, 0), (round(x) - 8, round(y) - 8, round(x + w) + 8, round(y + h) + 8))
                return canvas

            outside = canvas_outside(bottom_image)
            for notches in range(1, 13):
                window.xdo("click", 4)
                scrolled = window.capture()
                try:
                    terminal_glyphs(scrolled, crop, TERMINAL_OUTPUT)
                except AssertionError:
                    continue
                break
            else:
                raise AssertionError("wheel never exposed the rendered command in terminal history")

            def scrolled_line(image):
                require(identical(canvas_outside(image), outside), "terminal wheel also changed the canvas")
                return output_line(image)

            frame(window, receipt, "terminal-scrollback", scrolled_line, started)
            window.xdo("click", "--repeat", notches, "--delay", 15, 5)
            frame(window, receipt, "terminal-scroll-return", bottom, started)
            require(snapshot() == before, "terminal wheel changed the board")

            window.xdo("key", "ctrl+shift+Escape", "h")

            def drawer_open(image):
                require(match(image.getpixel((window.width - 8, window.canvas_height - 8)), "panel"),
                        "release-focus chord did not restore the canvas drawer shortcut")
                return dict(drawer=True)

            frame(window, receipt, "terminal-focus-release", drawer_open, started)
            window.xdo("key", "h")

            def drawer_closed(image):
                require(match(image.getpixel((window.width - 8, window.canvas_height - 8)), "background"),
                        "canvas drawer stayed open")
                return bottom(image)

            frame(window, receipt, "terminal-drawer-closed", drawer_closed, started)
            mouse(window, *body, "click", 1)

            def size(name):
                path = root / name

                def measured():
                    value = path.read_text().split() if path.exists() else []
                    require(len(value) == 2 and all(v.isdecimal() and int(v) > 0 for v in value),
                            f"no real stty size in {name}: {value}")
                    return list(map(int, value))

                command(window, f"stty size > {name}")
                return until(f"PTY size {name}", proc, measured)

            rows, cols = size("before-size")
            mouse(window, x + w / 2, y + 16, "mousedown", 1, "mousemove", "--window", window.id,
                  round(x + w / 2 + 16), round(y + 16 + 12), "mouseup", 1)

            def moved():
                current = object_on(endpoint, board, id)["frame"]
                require(near_frame(current, (x + 16, y + 12, w, h)), f"focused terminal header did not drag: {current}")
                return current

            until("terminal moved by header", proc, moved)
            x, y = x + 16, y + 12

            def handles_visible(image):
                ring = canvas_outline(image, window.width, window.canvas_height)
                require(ring and max(abs(a - b) for a, b in zip(ring, (x, y, x + w, y + h))) <= 3,
                        f"canvas selection has no terminal resize handles: {ring}")
                return dict(selection=ring)

            frame(window, receipt, "terminal-canvas-handles", handles_visible, started)
            mouse(window, x + w, y + h, "mousedown", 1, "mousemove", "--window", window.id,
                  round(x + w + 96), round(y + h + 72), "mouseup", 1)

            def resized():
                current = object_on(endpoint, board, id)["frame"]
                require(near_frame(current, (x, y, w + 96, h + 72)), f"terminal did not resize: {current}")
                return current

            resized_frame = until("terminal resized on canvas", proc, resized)
            w, h = resized_frame["w"], resized_frame["h"]
            frame(window, receipt, "terminal-resized", handles_visible, started)
            mouse(window, x + w / 2, y + h / 2, "click", 1)
            new_rows, new_cols = size("after-size")
            require(new_rows > rows and new_cols > cols, f"resize did not reach PTY: {(rows, cols)} -> {(new_rows, new_cols)}")
            detail.update(pty_size_before=[rows, cols], pty_size_after=[new_rows, new_cols], resized_frame=resized_frame)

            window.xdo("key", "ctrl+shift+Escape")
            window.quit()

        def detached():
            require(attached(0) == pid, "closing the viewer ended or replaced its owned session")
            no_children(pids)

        until("viewer detached and reaped", daemon, detached)
        detail.update(clients_after_quit=0, viewer_reaped=proc.returncode == 0)
        save()

        def reopened(window, image):
            y = round((window.canvas_height - resized_frame["h"]) / 2 + 16)
            require(match(image.getpixel((window.width // 2, y)), "header"), "reopened terminal header not drawn")
            return dict(header=True)

        with ExitStack() as zoomed:
            proc, log = zoomed.enter_context(box.child(
                "terminal-zoom", viewer, "--board", board, "--no-recent",
                env=dict(env, EASL_SOCKET=str(endpoint))))
            window = Window(box, display, proc)
            until("reattach before zoom", proc, lambda: attached(1))
            zoom_pids = until("attach child before zoom", proc,
                              lambda: terminal_children(proc, zmx, session))
            frame(window, receipt, "terminal-before-zoom", lambda image: reopened(window, image), time.monotonic())

            mouse(window, window.width / 2, window.canvas_height / 2, "click", 1)
            mouse(window, window.width - 24, window.canvas_height + 12, "click", 1)

            def switch_host(image):
                require(scrimmed(window, image), "Switch Host did not open")
                return {"open": True}

            frame(window, receipt, "terminal-switch-host", switch_host, time.monotonic())
            window.xdo("key", "--delay", 25, "Tab", "Tab", "Return")
            window.xdo("type", f"nc -U -N {endpoint}")
            window.xdo("key", "Return")

            def custom_relay(image):
                require(log.read_text().count(f"board.get loaded board={board} ") == 2,
                        "custom relay did not reload the board")
                require(not scrimmed(window, image), "Switch Host did not close after linking")
                require(attached(0) == pid, "custom relay replaced the owned session")
                no_children(zoom_pids)
                return reopened(window, image)

            frame(window, receipt, "terminal-custom-relay-static", custom_relay, time.monotonic())
            window.xdo("key", "--delay", 25, "ctrl+alt+super+o", "Return", "Return")
            require(until("local host switch reattaches", proc, lambda: attached(1)) == pid,
                    "switching back to local replaced the owned session")
            zoom_pids = until("attach child after host switch", proc,
                              lambda: terminal_children(proc, zmx, session))
            detail.update(auto_local_attached=True, custom_relay_detached=True, local_switch_same_shell=True)
            window.xdo("key", "2")

            def zoom_detached():
                attached(0)
                no_children(zoom_pids)

            until("zoom below readable detaches", proc, zoom_detached)
            window.xdo("key", "4")
            until("zoom in reattaches", proc, lambda: attached(1))
            zoom_pids = until("reattached child after zoom", proc,
                              lambda: terminal_children(proc, zmx, session))
            window.xdo("key", *(["Left"] * 18))
            until("terminal outside viewport detaches", proc, zoom_detached)
            window.quit()
            detail.update(zoom_detached=True, viewport_detached=True)
            save()

        saved = box.scratch / "terminal-reply.ndjson"
        saved.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=snapshot())) + "\n", encoding="utf-8")
        with ExitStack() as capture:
            window, _ = launch(capture, "terminal-capture", "--reply", saved)

            def static(image):
                require(match(image.getpixel((window.width // 2, window.canvas_height // 2 + 150)), "body"),
                        "--reply did not draw the static terminal card")
                detached()
                return dict(opaque_card=True, zmx_clients=0)

            frame(window, receipt, "terminal-capture-static", static, time.monotonic())
            mouse(window, window.width / 2, window.canvas_height / 2, "click", 1)
            window.quit()
        detached()

        with ExitStack() as delete:
            wire = LiveWire(box.home / "delete.sock", endpoint).start(box, delete)
            window, _ = launch(delete, "terminal-delete", "--socket", wire.path)
            require(until("reattach owned session", window.process, lambda: attached(1)) == pid,
                    "reopening the viewer replaced the owned session")
            pids |= until("second viewer attach child", window.process,
                          lambda: terminal_children(window.process, zmx, session))
            frame(window, receipt, "terminal-before-delete", lambda image: reopened(window, image), time.monotonic())
            mouse(window, window.width / 2, (window.canvas_height - resized_frame["h"]) / 2 + 16, "click", 1)

            def selected_for_delete(image):
                bounds = canvas_outline(image, window.width, window.canvas_height)
                require(bounds, "clicking the terminal header did not select it on the canvas")
                return dict(selection=bounds)

            frame(window, receipt, "terminal-selected-for-delete", selected_for_delete, time.monotonic())
            # A terminal ends what runs in it, so it asks first.
            window.xdo("key", "Delete", "ctrl+BackSpace")

            def deleted():
                require(not snapshot()["objects"], "canvas Delete left the terminal object")
                require(session not in sessions() and not (namespace / "logs" / f"{session}.log").exists(),
                        "deleting the terminal left its zmx session or log")
                no_children(pids)

            try:
                until("delete terminal ends its session", window.process, deleted)
            finally:
                detail["delete_wire"] = [
                    data for _, kind, data in wire.records()
                    if kind in ("request", "reply") and data.get("id") == "easl-viewer-edit"
                ]
            window.quit()
        detail.update(clients_reaped=True, terminal_deleted=True)
        save()


def prove_terminal_wheel_crossing(window, receipt, tile_frame):
    x, y, w, h = (round(tile_frame[k]) for k in "xywh")
    inside, outside = (x + w // 2, y + h // 2), (x - 24, y + h // 2)
    crop = (x + 2, y + TILE_HEADER + 2, x + w - 2, y + h - 2)
    require(outside[0] > 0, "wheel control needs canvas beside the terminal")
    anchor = ("mousemove", "--window", window.id)

    def header_y(image):
        rows = [row for row in range(window.canvas_height) if match(image.getpixel((inside[0], row)), "header")]
        require(len(rows) >= 20, f"no terminal header at x={inside[0]}")
        return rows[0]

    def bottom(image):
        prompt = terminal_glyphs(image, (crop[0], crop[3] - 36, crop[2], crop[3]), TERMINAL_PROMPT)
        top = header_y(image)
        return dict(header_y=top, prompt_pixels=prompt.histogram()[255])

    window.xdo("type", "--clearmodifiers", "fill; fill; fill; fill")
    window.xdo("key", "Return", "ctrl+shift+Escape")
    original = frame(window, receipt, "wheel-bottom", bottom, time.monotonic())
    original_y, original_body = header_y(original), original.crop(crop)

    def sample(name, args, different_from, *, equals=None, dispatch_limit_ms=None):
        time.sleep(SETTLE_S)
        started = time.monotonic()
        window.xdo(*args)
        dispatch_ms = elapsed(started)
        if dispatch_limit_ms is not None:
            require(dispatch_ms < dispatch_limit_ms, f"wheel dispatch exceeded one burst: {dispatch_ms} ms")

        def check(image):
            top, body = header_y(image), image.crop(crop)
            require(top == original_y, f"terminal wheel panned the canvas: header y {original_y} -> {top}")
            require(all(not identical(body, prior) for prior in different_from), "terminal history did not move")
            if equals is not None:
                require(identical(body, equals), "crossing did not scroll as far as two ticks inside the terminal")
            return dict(header_y=top, xdotool_dispatch_ms=dispatch_ms)

        return frame(window, receipt, name, check, started).crop(crop)

    def reset(ticks):
        time.sleep(SETTLE_S)
        window.xdo(*anchor, *inside, "click", "--repeat", ticks, "--delay", 15, 5)

        def at_bottom():
            image = window.capture()
            require(bottom(image)["header_y"] == original_y, "returning through history moved the board")
            require(identical(image.crop(crop), original_body), "wheel-down did not return to the same live prompt")

        until("return to live terminal before new burst", window.process, at_bottom)

    one = sample("wheel-one-inside", (*anchor, *inside, "click", 4), (original_body,))
    reset(1)
    two = sample("wheel-two-inside", (*anchor, *inside, "click", "--repeat", 2, "--delay", 15, 4),
                 (original_body, one))
    reset(2)
    sample("wheel-crossing", (*anchor, *inside, "click", "--delay", 15, 4, *anchor, *outside,
                             "click", "--delay", 15, 4), (original_body, one), equals=two, dispatch_limit_ms=250)

    time.sleep(SETTLE_S)
    window.xdo("click", 4)

    def panned(image):
        top = header_y(image)
        dy = top - original_y
        require(dy > 0, "fresh wheel burst on canvas did not pan")
        shifted = (crop[0], crop[1] + dy, crop[2], crop[3] + dy)
        require(identical(image.crop(shifted), two), "canvas pan changed the terminal's history")
        return dict(header_y=top, pan_y=dy)

    frame(window, receipt, "wheel-fresh-canvas-pan", panned, time.monotonic())


# shortcut: these are luminance-85 ink masks from the settled Fable/Sol R2 X11 frames at 96 DPI and 1x.
# The status masks include the following middle dot. Recut the masks if the replay's UI font or scale changes.
TERMINAL_CAPTIONS = {
    "Live": (41, (
        0x00300000000, 0x18000000000, 0x18000000000, 0x183633e0000, 0x18363770000,
        0x18332630003, 0x183367f0003, 0x18316600000, 0x1831c730000, 0x1fb1c3e0000,
    )),
    "Captured snapshot": (139, (
        0x00000000000000300000000000c00000000, 0x00000000000000300000000000c00000000,
        0x1f800018000000300000000000c000c0000, 0x38c00018000000300000000000c000c0000,
        0x301f1fbec6f9e3f03e7c7c7e7cfc79f0000, 0x30039d98c6e3337036660e7664ececc0000,
        0x600198d8c6c636302066066360c4c6c0003, 0x301f98d8c6c7f6303e467e633cc4c6c0003,
        0x301998d8c6c60630064666630ec4c6c0000, 0x38db9d98cec3337066466e766ec4ecc0000,
        0x1f9f9f8e7ec1e3f03e467e7e7cc47c70000, 0x00001800000000000000006000000000000,
        0x00001800000000000000006000000000000, 0x00001800000000000000006000000000000,
    )),
    "Terminal session belongs to another Easl board, instance, or tile": (384, (
        0x000000000000c00000000000008001000000000000000000060000000000302000000060000000000000000000000300,
        0xff0000020000c0000000200000800100000000100000000046000007e000302000000060080006000000000000031b00,
        0x100000000000c00000000000008001000000001000000000460000060000302000000060000006000000000000030300,
        0x11e3fef27e78c0e1c78e23cf80f8f11e7e3e783cf03e3e3cffe3cf86078f303e3cf8f7e009f1efbc7c38f001e3c3db1c,
        0x13333bb2760cc193665926ccc0c99936766ec8119803336647666e0600ccb032660cc6e0099926066665980333031b36,
        0x121231126204c1863418246c408d89236246c0118803236246242c07e0483023460ccc600989060262c1880312031b63,
        0x13f23112627cc0e7f38e2c6c408df96362c67811881f23624627ec0607c73023427c8c600989e63e62c1f80312031b7f,
        0x120231126244c01600c1246c408d812362460c118833236246240c060441b02346cc8c600988366262c1800312031b60,
        0x13123112624cc11324d126cc40c98936626ecc119833236666262c0604c9b03266cc86ec098b36666265898332031b32,
        0x11e23112627cc0f1e78f23cc40f8f91e623e781cf01f233c7e23cc07e7cf303e3c7c87ec0989e3be6238f901e201db1e,
        0x000000000000000000000000000000000006000000000000000000000000000000008000000000000010000000000,
        0x00000000000000000000000000000000004c000000000000000000000000000000000000000000000000000000000,
        0x000000000000000000000000000000000038000000000000000000000000000000000000000000000000000000000,
    )),
}


def terminal_caption_error(image, crop, text):
    """Least differing pixels at any whole-pixel offset, divided by the caption's ink pixel count."""
    width, template = TERMINAL_CAPTIONS[text]
    band = image.crop(crop).convert("L").point(lambda v: 255 if v >= 85 else 0, "1")
    packed, stride = band.tobytes(), (band.width + 7) // 8
    rows = [int.from_bytes(packed[i:i + stride], "big") for i in range(0, len(packed), stride)]
    pad = -band.width % 8
    mask = (1 << width) - 1
    error = min(sum(((rows[i] >> shift & mask) ^ ink).bit_count() for i, ink in enumerate(template, y))
                for y in range(band.height - len(template) + 1)
                for shift in range(pad, pad + band.width - width + 1))
    return error / sum(ink.bit_count() for ink in template)


def prove_terminal_regressions(box, viewer, easld, receipt, save, *, zmx):
    detail = receipt["terminal"]
    detail["layout"] = dict(home="<scratch>/home", socket="<scratch>/socket/easl.sock")
    gate, owner_gate = box.scratch / "fail-get", box.scratch / "wrong-owner"
    trace = box.scratch / "zmx-get.tsv"
    message = "private terminal host temporarily unavailable"
    gate.touch()
    trace.touch()
    bin_dir = box.scratch / "viewer-bin"
    bin_dir.mkdir()
    wrapper = bin_dir / "zmx"
    wrapper.write_text(rf"""#!/usr/bin/env python3
import os
import re
import subprocess
import sys
import time

argv = [{str(zmx)!r}, *sys.argv[1:]]
if sys.argv[1:2] == ["get"]:
    outcome = "pass"
    if os.path.exists({str(gate)!r}):
        outcome = {message!r}
    elif os.path.exists({str(owner_gate)!r}):
        outcome = "owner-mismatch"
    with open({str(trace)!r}, "a", encoding="utf-8") as trace:
        print(time.monotonic(), sys.argv[2], os.environ["ZMX_DIR"], outcome, sep="\t", file=trace)
    if outcome == {message!r}:
        print(outcome, file=sys.stderr)
        sys.exit(69)
    if outcome == "owner-mismatch":
        result = subprocess.run(argv, stdout=subprocess.PIPE)
        if result.returncode:
            sys.exit(result.returncode)
        labels, replaced = re.subn(rb"(?<!\S)canvas\.home=\S+", b"canvas.home=private_wrong_owner", result.stdout)
        if replaced != 1:
            sys.exit("private zmx get did not return exactly one canvas.home label")
        sys.stdout.buffer.write(labels)
        sys.exit(0)
os.execv(argv[0], argv)
""", encoding="utf-8")
    wrapper.chmod(0o700)

    def trace_rows():
        return [line.split("\t") for line in trace.read_text().splitlines()]

    def save_trace():
        (box.out / "zmx-get.tsv").write_text(box.normalize(trace.read_text()), encoding="utf-8")
        detail["get_calls"] = len(trace_rows())
        save()

    def footer_shot(window, name, *, writable):
        caption, left, right = ("Live", 70, 119) if writable else ("Captured snapshot", 66, 210)
        y = window.canvas_height

        def check(image):
            status_error = terminal_caption_error(image, (left, y, right, y + 23), caption)
            require(status_error == 0, f"footer does not say {caption!r}: glyph error {status_error:.2f}")
            return dict(footer(window, image), status=caption)

        image = frame(window, receipt, f"{name}-rest", check, time.monotonic())
        band = image.crop((0, window.canvas_height, window.width, window.height))
        band.resize((band.width * 2, band.height * 2), Image.Resampling.NEAREST).save(box.out / f"{name}-footer.png")

    with owned_terminal_board(box, easld, detail, save, zmx=zmx, split_socket=True) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, sessions = host
        stack.callback(save_trace)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}")
        require("EASL_TERMINAL_HOME" not in env and "ZMX_DIR" not in env, "viewer must discover terminal home")
        with box.child("terminal-regressions", viewer, "--socket", endpoint, "--board", board, env=env) as (proc, _):
            window = Window(box, display, proc)

            footer_shot(window, "live", writable=True)
            window.xdo("key", "ctrl+t")

            def created():
                snapshot = rpc(endpoint, "board.get", board=board)
                objects = snapshot["objects"]
                require(len(objects) == 1 and objects[0]["type"] == "terminal", "New Terminal did not create one terminal")
                return snapshot, objects[0]

            original, tile = until("terminal created at split socket", proc, created)
            id = tile["id"]
            box.identities[id] = "<terminal-tile>"
            x, y, w, h = (round(tile["frame"][k]) for k in "xywh")
            crop = (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)
            session = f"canvas-{id}"

            def clients(count):
                rows = sessions()
                require(set(rows) == {session}, f"expected only session {session}, got {sorted(rows)}")
                return owned_terminal_pid(rows, box.home, board, id, count)

            pid = until("owned session started despite the viewer's failure", proc, lambda: clients(0))

            def get(index, outcome, timeout=10):
                def observed():
                    rows = trace_rows()
                    require(len(rows) > index, f"zmx get call {index + 1} did not occur")
                    uptime, target, used_namespace, result = rows[index]
                    require((target, used_namespace, result) == (session, str(namespace), outcome),
                            f"unexpected zmx get call {index + 1}: {rows[index]}")
                    return float(uptime)

                return until(f"viewer zmx get #{index + 1}", proc, observed, timeout=timeout)

            def failed(name, first, *, selected=False):
                initial = get(first, message)
                automatic = get(first + 1, message)
                require(automatic - initial >= 1.5, "visible host failure retried without backoff")
                require(clients(0) == pid, "failed attach replaced the session")
                time.sleep(SETTLE_S)
                if selected:
                    window.xdo("mousemove", "--window", window.id, x + w // 2, y + TILE_HEADER // 2, "click", 1)

                def check(image):
                    require(bright_pixels(image, (x + w - 110, y + 4, x + w - 6, y + TILE_HEADER - 1)) >= 10,
                            "no retry label ink in the terminal header")
                    require(bright_pixels(image, (x + 3, y + TILE_HEADER, x + w - 3, y + TILE_HEADER + 75)) >= 80,
                            "no diagnostic line ink under the terminal header")
                    if selected:
                        bounds = canvas_outline(image, window.width, window.canvas_height)
                        require(bounds and max(abs(a - b) for a, b in zip(bounds, (x, y, x + w, y + h))) <= 3,
                                "failed terminal is not selected for R")
                    return dict(zmx_clients=0, expected_diagnostic=f"zmx get: {message}",
                                auto_retry_ms=round((automatic - initial) * 1000))

                image = frame(window, receipt, name, check, time.monotonic())
                card_crop = image.crop((x, y, x + w, y + TILE_HEADER + 75))
                card_crop.resize((card_crop.width * 2, card_crop.height * 2), Image.Resampling.NEAREST).save(
                    box.out / f"{name}-card.png")
                require(len(trace_rows()) == first + 2, "failure kept polling after its one visible retry")
                save()

            def zoom_out(name=None):
                window.xdo("key", "2")

                def zoomed(image):
                    require(match(image.getpixel((x + w // 2, y + TILE_HEADER // 2)), "background"),
                            "terminal stayed at readable zoom")
                    require(clients(0) == pid, "zoom out replaced the session")
                    return dict(zmx_clients=0)

                frame(window, receipt, name or f"retry-zoom-out-{len(trace_rows())}", zoomed, time.monotonic())

            def live_output(name, text, expected_get, prior=None, *, command=None):
                get(expected_get, "pass", timeout=1.25)
                require(until("one client in daemon namespace", proc, lambda: clients(1)) == pid,
                        "retry replaced the owned session")
                until("matching viewer zmx child", proc, lambda: terminal_children(proc, zmx, session))
                until("terminal prompt rendered on the tile", proc,
                      lambda: terminal_glyphs(window.capture(), crop, TERMINAL_PROMPT))
                window.xdo("mousemove", "--window", window.id, x + w // 2, y + h // 2, "click", 1)
                window.xdo("type", "--clearmodifiers", command or f"echo {text}")
                window.xdo("key", "Return")

                def rendered(image):
                    marker = box.cwd / "live-output"
                    require(marker.exists() and marker.read_text().splitlines() == [text],
                            f"the owned shell did not execute echo {text}")
                    glyphs = terminal_glyphs(image, crop, TERMINAL_OUTPUT)
                    require(prior is None or not identical(glyphs, prior), "retry left the previous output on the tile")
                    return dict(text=text, glyph_pixels=glyphs.histogram()[255], zmx_clients=1, session_pid=pid)

                image = frame(window, receipt, name, rendered, time.monotonic())
                require(clients(1) == pid, "live terminal output used another session")
                save()
                return terminal_glyphs(image, crop, TERMINAL_OUTPUT)

            failed("transient-before-zoom-retry", 0)
            zoom_out()
            gate.unlink()
            window.xdo("key", "4")
            after_zoom = live_output("split-namespace-after-zoom-retry", "P14_SPLIT_SOCKET", 2)

            window.xdo("key", "ctrl+shift+Escape")
            zoom_out()
            gate.touch()
            window.xdo("key", "4")
            failed("transient-before-selected-r", 3, selected=True)
            gate.unlink()
            window.xdo("key", "r")
            resumed = "P14_OWNER_R_RESUMED_SAME_SHELL"
            after_r = live_output("split-namespace-after-selected-r", "P14_R_RESUMED_SAME_SESSION", 5, prior=after_zoom,
                                  command=f"proof_resume={resumed}; echo P14_R_RESUMED_SAME_SESSION")
            require(len(trace_rows()) == 6, "extra zmx get calls after the successful retry")

            window.xdo("key", "ctrl+shift+Escape")
            zoom_out()
            owner_gate.touch()
            window.xdo("key", "4")
            get(6, "owner-mismatch")
            refused_gets = 7
            refusal = detail["ownership_refusal"] = dict(rewritten_label="canvas.home", first_get_call=refused_gets,
                                                        session_pid=pid)
            diagnostic = "Terminal session belongs to another Easl board, instance, or tile"

            def refusal_frame(name, *, selected=False):
                body = (x + 4, y + TILE_HEADER, x + w - 4, y + TILE_HEADER + 40)

                def check(image):
                    error = terminal_caption_error(image, body, diagnostic)
                    # The card can land at a different subpixel offset from the reference.
                    require(error <= .05, f"terminal card does not say {diagnostic!r}: glyph error {error:.3f}")
                    require(clients(0) == pid, "ownership refusal attached to or replaced the shell")
                    observed = dict(diagnostic=diagnostic, diagnostic_glyph_error=error, zmx_clients=0, session_pid=pid)
                    if selected:
                        bounds = canvas_outline(image, window.width, window.canvas_height)
                        require(bounds and max(abs(a - b) for a, b in zip(bounds, (x, y, x + w, y + h))) <= 3,
                                "refused terminal is not selected for R")
                        observed["selected_for_r"] = True
                    return observed

                return frame(window, receipt, name, check, time.monotonic())

            def no_owner_retry(phase, observe_s=0):
                since = time.monotonic()
                if observe_s:
                    time.sleep(observe_s)
                extra = len(trace_rows()) - refused_gets
                refusal[phase] = dict(observed_ms=elapsed(since), additional_gets=extra)
                require(proc.poll() is None, f"viewer exited during ownership refusal ({phase})")
                require(extra == 0, f"ownership refusal sent {extra} extra zmx get calls ({phase})")
                require(clients(0) == pid, f"ownership refusal attached to or replaced the shell ({phase})")
                save()

            rejected = refusal_frame("owner-refusal")
            card_crop = rejected.crop((x, y, x + w, y + TILE_HEADER + 40))
            card_crop.resize((card_crop.width * 2, card_crop.height * 2), Image.Resampling.NEAREST).save(
                box.out / "owner-refusal-card.png")
            no_owner_retry("idle", 2.6)
            zoom_out("owner-refusal-zoom-out")
            no_owner_retry("zoom_out")
            window.xdo("key", "4")
            refusal_frame("owner-refusal-zoom-in")
            no_owner_retry("zoom_in", 2.6)

            window.xdo("mousemove", "--window", window.id, x + w // 2, y + TILE_HEADER // 2, "click", 1)
            refusal_frame("owner-refusal-selected", selected=True)
            no_owner_retry("selected")
            owner_gate.unlink()
            window.xdo("key", "r")
            live_output("owner-refusal-after-selected-r", resumed, refused_gets, prior=after_r,
                        command='echo "$proof_resume"')
            refusal["manual_r"] = dict(additional_gets=len(trace_rows()) - refused_gets, same_shell=True)
            require(refusal["manual_r"]["additional_gets"] == 1, "selected R did not send exactly one zmx get")
            expected_gets = refused_gets + 1
            save()
            prove_terminal_wheel_crossing(window, receipt, tile["frame"])
            require(len(trace_rows()) == expected_gets, "extra zmx get calls while using the recovered terminal")
            require(rpc(endpoint, "board.get", board=board) == original, "retry, terminal typing or wheel changed the board")
            window.quit()

        require(until("live viewer detached", daemon, lambda: clients(0)) == pid, "closing the live viewer replaced zmx")
        saved = box.scratch / "terminal-reply.ndjson"
        saved.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=original)) + "\n", encoding="utf-8")
        with box.child("terminal-regressions-reply", viewer, "--reply", saved, "--board", board, env=env) as (proc, _):
            window = Window(box, display, proc)
            footer_shot(window, "reply", writable=False)
            window.quit()
        detail["reply_get_calls"] = len(trace_rows()) - expected_gets
        require(clients(0) == pid and detail["reply_get_calls"] == 0, "saved reply attempted to attach to the terminal")
        detail.update(viewer_reattached_same_session=True, session_pid=pid, clients_after_quit=0)
        save()


IMAGE_SWATCHES = {
    "red": (255, 0, 0, 255),
    "green": (0, 255, 0, 255),
    "blue": (0, 0, 255, 255),
    "transparent": (255, 0, 255, 0),
    "half-alpha": (255, 255, 0, 128),
}
IMAGE_ROWS = (("red", "green", "blue", "transparent", "half-alpha"),
              ("blue", "red", "green", "half-alpha", "transparent"))


def image_tile_pixels(image, rect, zoom):
    x, y, w, h = rect
    header = TILE_HEADER * zoom
    body_top, body_h = y + 1 + header, h - header - 2
    art_w = min(w - 2, body_h * 2)
    art_h = art_w / 2
    left, top = x + (w - art_w) / 2, body_top + (body_h - art_h) / 2
    samples = {}

    def pixel(label, at, expected):
        at = tuple(map(math.floor, at))
        rgb = image.getpixel(at)
        require(rgb == expected, f"{label} at {at}: got RGB {rgb}, expected {expected}")
        samples[label] = dict(point=at, rgb=rgb)

    for row, names in enumerate(IMAGE_ROWS):
        for column, name in enumerate(names):
            r, g, b, alpha = IMAGE_SWATCHES[name]
            rgb = tuple((channel * alpha + tile * (255 - alpha) + 127) // 255
                        for channel, tile in zip((r, g, b), COLORS["body"]))
            pixel(f"{name}-{row}", (left + (column + .5) * art_w / 5, top + (row + .5) * art_h / 2), rgb)
    pixel("header", (x + w - 16 * zoom, y + header / 2), COLORS["header"])
    pixel("outside", (x + w + 4, y + h * .75), COLORS["background"])
    # Probe both sides of the letterbox and just inside the picture so centered, cropped and stretched art differ.
    if left - x > 8:
        mid = top + art_h / 4
        pixel("inside-left", (max(0, left + 4), mid), (255, 0, 0))
        if left >= 8:
            pixel("left-letterbox", (left - 4, mid), COLORS["body"])
        pixel("inside-right", (left + art_w - 4, mid), (140, 140, 12))
        pixel("right-letterbox", (left + art_w + 4, mid), COLORS["body"])
    else:
        col = left + art_w / 10
        pixel("top-letterbox", (col, top - 4), COLORS["body"])
        pixel("inside-top", (col, top + 4), (255, 0, 0))
        pixel("inside-bottom", (col, top + art_h - 4), (0, 0, 255))
        pixel("bottom-letterbox", (col, top + art_h + 4), COLORS["body"])
    return samples


IMAGE_HINTS = {"No image preview": (15, 36, 46), "Image file not found": (36, 17, 19, 33),
               "Image file unreadable": (36, 17, 67)}
# A failure is a diagnostic in the body's first row: error ink on the error surface, in the hint's 12 px medium face, so
# its words keep their widths. ERROR text reaches a red of 143 on its surface at the coverage where INK reaches 125 on a
# tile: 43 + (125 - 25) / (237 - 25) * (255 - 43).
IMAGE_FAILURES = {"Image file not found", "Image file unreadable"}
DIAGNOSTIC_RED = 143


def image_caption_pixels(image, rect, zoom, *, hint, dock_top):
    x, y, w, h = map(round, rect)
    header = round(TILE_HEADER * zoom)
    title = bright_pixels(image, (x + 8, y + 2, x + w - 8, y + header))
    require(title >= 8, f"missing image tile title at {rect}")
    crop = image.crop((x + 4, y + header + 2, x + w - 4, min(y + h - 4, dock_top)))
    band = None
    if hint in IMAGE_FAILURES:
        surface = [j for j in range(crop.height) if any(
            max(abs(a - b) for a, b in zip(crop.getpixel((i, j)), COLORS["error"])) <= 2 for i in range(crop.width))]
        require(surface and surface[-1] - surface[0] < 17 * zoom, f"missing {hint!r} diagnostic row at {rect}: {surface}")
        band = (0, surface[0], crop.width, surface[-1] + 1)
    plain = crop.copy()
    if band:
        plain.paste(COLORS["body"], band)
    red, green, blue = plain.split()
    require(not ImageChops.difference(red, green).getbbox() and not ImageChops.difference(green, blue).getbbox(),
            f"unexpected picture in text-only image tile at {rect}")
    ink = bright_pixels(plain, (0, 0, *plain.size))
    if band:
        line = crop.crop(band).getchannel("R").point(lambda value: 255 if value >= DIAGNOSTIC_RED else 0)
        require(line.getbbox(), f"missing {hint!r} diagnostic text at {rect}")
    else:
        mask = red.point(lambda value: 255 if value >= 125 else 0)
        require(mask.getbbox(), f"missing image body text at {rect}")
        _, rows = mask.getprojection()
        bottom = mask.getbbox()[3]
        top = max((y + 1 for y in range(bottom) if not rows[y]), default=0)
        line = mask.crop((0, top, mask.width, bottom))
    left, _, right, _ = line.getbbox()
    expected = IMAGE_HINTS[hint]
    if zoom < 1:
        # The gaps between small words are as narrow as those in them: compare the width of the whole line.
        full = (sum(expected) + 4 * (len(expected) - 1)) * zoom
        require(abs(right - left - full) <= 4, f"expected {hint!r} {full:g} px wide at {rect}, got {right - left}")
        return dict(title_ink=title, body_ink=ink, hint=hint, hint_width=right - left, diagnostic=band is not None)
    columns, _ = line.getprojection()
    # Compare the hint's word widths, not its caption, path, antialiasing, or absolute position.
    widths = []
    start = left
    for inked, span in groupby(range(left, right), key=columns.__getitem__):
        gap = list(span)
        if not inked and len(gap) >= 3:
            widths.append(gap[0] - start)
            start = gap[-1] + 1
    widths.append(right - start)
    require(len(widths) == len(expected) and all(abs(a - b) <= 2 for a, b in zip(widths, expected)),
            f"expected {hint!r} at {rect}, got word widths {widths} (expected {expected})")
    return dict(title_ink=title, body_ink=ink, hint=hint, hint_word_widths=widths, diagnostic=band is not None)


def prove_large_images(box, stack, viewer, endpoint, reads, receipt):
    root = box.scratch / "large-images"
    root.mkdir()
    colors = ((255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 0), (255, 0, 255))
    cards = []
    for i, rgb in enumerate(colors):
        path = f"large-{i}.png"
        Image.new("RGB", (2304, 2304), rgb).save(root / path, compress_level=1)
        cards.append(card(f"obj_image_large{i}", "image", (1280 * i, 0, 880, 400), 2, 1,
                          title=f"Large preview {i}", path=path))
    board = seed(box.home, root, cards)
    box.identities[board] = "<large-images-board>"
    rpc(endpoint, "board.open", root=str(root))
    display, env = software_display(box, stack, screen=(2048, 1400), name="xvfb-large")
    env = dict(env, GPUI_X11_SCALE_FACTOR="2")
    first = len(reads())
    detail = receipt["images"]["large"] = {}
    with box.child("images-large", viewer, "--socket", endpoint, "--board", board, "--no-recent",
                   env=env) as (proc, _):
        window = Window(box, display, proc, scale=2)
        point = (window.width // 2, window.canvas_height // 2)

        def fitted():
            image = window.capture()
            require(image.getpixel(point) == COLORS["body"]
                    and image.getpixel((point[0] + 128, point[1])) == COLORS["background"],
                    "large-image board has not painted its fit view")

        until("large-image board fit", proc, fitted)
        window.xdo("key", "4")
        # Four decoded squares fill 64 MiB. The fifth evicts the first (tile 2), not the warm tile 0.
        visits = (2, 1, 0, 3, 4, 0, 2)
        for step, i in enumerate(visits):
            started = time.monotonic()
            if step:
                window.xdo("key", "slash", "type", "--delay", 0, f"Large preview {i}")
                window.xdo("key", "Return")

            def painted(image):
                rgb = image.getpixel(point)
                require(rgb == colors[i], f"large tile {i} at {point}: got {rgb}, expected {colors[i]}")
                return dict(tile=i, point=point, rgb=rgb)

            frame(window, receipt, f"images-large-{step}-tile-{i}", painted, started)

        with terminal_damage(window) as damage:
            quiet(proc)
            damage()
            sample = idle(proc.pid, seconds=1)
            detail["idle"] = dict(sample, redraws=damage())
        detail["peak_rss_kib"] = peak_rss_kib(proc.pid)
        records = detail["previews"] = reads()[first:]
        require([row["tile"] for row in records] == ["large2", "large1", "large0", "large3", "large4", "large2"],
                f"expected one re-fetch of the oldest raster and no idle reads, got {records}")
        require(all(row["maxPixels"] == 2048 and row["output"] == (2048, 2048) and row["png_bytes"] > 0
                    for row in records), f"expected 2048-square rasters: {records}")
        require(detail["idle"]["redraws"] == 0, f"large-image viewer redrew while idle: {detail['idle']}")
        window.quit()


def prove_images(box, viewer, easld, receipt, save):
    root = box.scratch / "images"
    root.mkdir()
    source = Image.new("RGBA", (1280, 640))
    draw = ImageDraw.Draw(source)
    for row, names in enumerate(IMAGE_ROWS):
        for column, name in enumerate(names):
            draw.rectangle((256 * column, 320 * row, 256 * (column + 1) - 1, 320 * (row + 1) - 1),
                           fill=IMAGE_SWATCHES[name])
    # easld returns original when a preview would not save bytes, even if the raster needs scaling.
    source.save(root / "swatches.png", compress_level=0)
    # A header that easld leaves to the viewer, which reads the file over a socket and cannot decode it.
    (root / "photo.heic").write_bytes(b"\0\0\0\x18ftypheic" + bytes(64))
    tiles = {
        "main": ((390, 120, 376, 168), "swatches.png", "Preview pixel fixture"),
        "short": ((820, 96, 180, 78), "swatches.png", "Short image"),
        "outside": ((1190, 120, 176, 76), "swatches.png", "Initially offscreen at 100%"),
        "original": ((820, 214, 320, 136), "photo.heic", "Unsupported photo"),
        "missing": ((820, 368, 280, 136), "missing.png", "Image file unavailable"),
    }
    cards = [card(f"obj_image_{name}", "image", rect, 2, 1, title=title, path=path)
             for name, (rect, path, title) in tiles.items()]
    # Fix the fit bounds to 1400 × 520 so the board starts at 50%.
    cards += [card("obj_fit_origin", "note", (0, 0, 40, 40), 1, 1),
              card("obj_fit_extent", "note", (1360, 480, 40, 40), 1, 1)]
    board = seed(box.home, root, cards)
    box.identities[board] = "<images-board>"
    endpoint = box.scratch / "images.sock"
    with ExitStack() as stack:
        daemon = stack.enter_context(box.daemon("images-easld", easld, endpoint, trace_host_reads=True))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "image board did not open")
        require(rpc(endpoint, "image.preview", id="obj_image_original", maxPixels=128)["kind"] == "original",
                "HEIC fixture did not select the original fallback")
        rpc(endpoint, "image.preview", id="obj_image_missing", maxPixels=128, error="not_found")
        display, env = software_display(box, stack)

        def reads():
            log = (box.scratch / "images-easld.log").read_text()
            return [dict(tile=tile, maxPixels=int(tier), output=(int(w), int(h)), png_bytes=int(size))
                    for tile, tier, w, h, size in re.findall(
                        r"image\.preview object=obj_image_(\w+) maxPixels=(\d+) output=(\d+)x(\d+) PNG_payload_bytes=(\d+)",
                        log)]

        modes = (("relay", "--relay", shlex.join(("nc", "-U", "-N", str(endpoint)))),
                 ("socket", "--socket", endpoint))
        for mode, flag, address in modes:
            first = len(reads())
            detail = receipt["images"][mode] = dict(previews={}, edits={})
            started = time.monotonic()
            with box.child(f"images-{mode}", viewer, flag, address, "--board", board, "--no-recent",
                           env=env) as (proc, _):
                window = Window(box, display, proc)
                cx, cy = window.width / 2, window.canvas_height / 2
                original = tiles["main"][0]
                host_before = object_on(endpoint, board, "obj_image_main")

                def project(rect, zoom, pan):
                    x, y, w, h = rect
                    return (cx + (x - 700) * zoom + pan[0], cy + (y - 260) * zoom + pan[1], w * zoom, h * zoom)

                def look(label, zoom, states, *, pan=(0, 0), main=original, selected=False):
                    rect = project(main, zoom, pan)

                    def check(image):
                        observations = {}
                        dock_top = prompt_dock_top(image, window.canvas_height)
                        for name, state in states.items():
                            target = rect if name == "main" else project(tiles[name][0], zoom, pan)
                            observations[name] = (image_tile_pixels(image, target, zoom) if state == "pixels"
                                                  else image_caption_pixels(image, target, zoom, dock_top=dock_top,
                                                                            hint=state))
                        if selected:
                            x, y, w, h = rect
                            ring = canvas_outline(image, window.width, window.canvas_height)
                            require(ring and max(abs(a - b) for a, b in zip(ring, (x, y, x + w, y + h))) <= 2,
                                    f"image did not keep its selection ring: {ring}")
                            handle = tuple(map(round, (x + w, y + h)))
                            require(match(image.getpixel(handle), "ink"), f"image resize handle missing at {handle}")
                            observations["selection"] = ring
                        return dict(zoom=zoom, pan=pan, tiles=observations)

                    frame(window, receipt, f"images-{mode}-{label}", check, started)

                def checkpoint(label, expected):
                    def check():
                        records = reads()[first:]
                        tiers = {}
                        for row in records:
                            tile, tier = row["tile"], row["maxPixels"]
                            tiers.setdefault(tile, []).append(tier)
                            invalidated = label == "path-change" and tile == "main" and len(tiers[tile]) == len(expected[tile])
                            negative = tile in ("original", "missing") or invalidated
                            if negative:
                                require(row["output"] == (0, 0) and not row["png_bytes"], f"unexpected raster: {row}")
                            else:
                                require(row["output"] == (tier, tier // 2) and row["png_bytes"] > 0,
                                        f"missing or wrong-size raster: {row}")
                        require(tiers == expected, f"{label}: expected preview tiers {expected}, got {tiers}")
                        return records

                    detail["previews"][label] = until(label, proc, check)
                    save()

                fallback = dict(original="No image preview" if mode == "relay" else "Image file unreadable",
                                missing="Image file not found")
                fitted = dict(fallback, main="pixels", short="pixels", outside="pixels")
                expected = {name: [128 if name in ("short", "outside") else 256] for name in tiles}
                look("fit-50", .5, fitted)
                checkpoint("fit-50", expected)

                def act(*args):
                    nonlocal started
                    started = time.monotonic()
                    window.xdo(*args)

                def sample_idle():
                    with terminal_damage(window) as damage:
                        quiet(proc)
                        damage()
                        sample = idle(proc.pid, seconds=1)
                        return dict(sample, redraws=damage())

                act("key", "2")
                quiet(proc)
                x, y, w, h = project(original, .25, (0, 0))
                require(window.capture().getpixel((round(x + w / 2), round(y + h / 2))) == COLORS["body"],
                        "idle baseline still shows the image")
                baseline = detail["idle_without_previews"] = sample_idle()
                act("key", "3")
                look("fit-cache", .5, fitted)
                checkpoint("fit-cache", expected)

                # The 100% frame must still paint the lower tier when the private host cannot send an upgrade.
                try:
                    daemon.send_signal(signal.SIGSTOP)
                    act("key", "4")
                    look("zoom-100-before-upgrade", 1, {"main": "pixels"})
                    require(reads()[first:] == detail["previews"]["fit-50"], "paused daemon served another preview")
                finally:
                    daemon.send_signal(signal.SIGCONT)
                zoomed = dict(fallback, main="pixels", short="pixels")
                look("zoom-100", 1, zoomed)
                expected = dict(expected, main=[256, 512], short=[128, 256], original=[256, 512])
                checkpoint("zoom-100", expected)

                started = time.monotonic()
                window.drag((940, 470), (716, 482))
                look("pan-reveals-offscreen-tile", 1, dict(zoomed, outside="pixels"), pan=(-224, 12))
                expected = dict(expected, outside=[128, 256])
                checkpoint("pan", expected)
                window.drag((716, 482), (940, 470))
                act("key", "3")
                look("zoom-out-keeps-tier", .5, fitted)
                checkpoint("zoom-out", expected)

                if mode == "socket":
                    act("key", "4")
                    look("zoom-back-uses-cache", 1, zoomed)
                    require(object_on(endpoint, board, "obj_image_main") == host_before, "pan/zoom edited the image")
                    moved = translated(original, (40, 32))
                    x, y, w, h = project(original, 1, (0, 0))
                    gestures = (("move", (x + 36, y + 13), (40, 32), moved),
                                ("resize", (x + w + 40, y + h + 32), (8, 80),
                                 (*moved[:2], w + 8, h + 80)))
                    for name, start, (dx, dy), target in gestures:
                        px, py = map(round, start)
                        act("mousemove", "--window", window.id, px, py, "mousedown", 1,
                            "mousemove", "--window", window.id, px + dx, py + dy)
                        look(f"live-{name}", 1, {"main": "pixels"}, main=target, selected=True)
                        require(object_on(endpoint, board, "obj_image_main") == host_before,
                                f"{name} persisted before mouse-up")
                        act("mouseup", 1)

                        def persisted():
                            obj = object_on(endpoint, board, "obj_image_main")
                            require(near_frame(obj["frame"], target) and obj["rev"] > host_before["rev"],
                                    f"image {name} was not saved: {obj['frame']}")
                            return obj

                        host_before = until(f"image {name} persisted", proc, persisted)
                        expected = dict(expected, main=[*expected["main"], 512])
                        checkpoint(name, expected)
                        look(f"saved-{name}", 1, {"main": "pixels"}, main=target, selected=True)
                        detail["edits"][name] = dict(frame=host_before["frame"], rev=host_before["rev"])

                    started = time.monotonic()
                    rpc(endpoint, "object.update", board=board, id="obj_image_main", rev=host_before["rev"],
                        props=dict(path="missing.png"))
                    look("path-change-clears-preview", 1, {"main": fallback["missing"]}, main=target, selected=True)
                    expected = dict(expected, main=[*expected["main"], 512])
                    checkpoint("path-change", expected)

                resting = detail["idle"] = sample_idle()
                require(resting["redraws"] == baseline["redraws"] == 0
                        and resting["cpu_ms"] <= baseline["cpu_ms"] + IDLE_SLACK_MS
                        and resting["slices"] <= baseline["slices"] + IDLE_SLACK_SLICES,
                        f"{mode}: image idle activity exceeded baseline: {resting} vs {baseline}")
                detail["peak_rss_kib"] = peak_rss_kib(proc.pid)
                require(detail["peak_rss_kib"] <= PERF_BUDGET["peak_rss_kib"], f"{mode}: exceeded RSS budget")
                require(reads()[first:] == detail["previews"]["path-change" if mode == "socket" else "zoom-out"],
                        f"{mode}: repeated preview requests while idle")
                window.quit()
                save()

        prove_large_images(box, stack, viewer, endpoint, reads, receipt)
        save()


CODE_LINES = 560
CODE_HIGHLIGHT = (80, 81, 82)
CODE_BODY_TOP = TILE_HEADER + 1 + 4 + 16
CODE_FRAME = (32, 64, 602, 270)
CODE_FALLBACKS = {"missing": (656, 64, 192, 112), "refused": (656, 208, 192, 112)}
CODE_CAPPED = (656, 336, 192, 112)


def code_source_line(line):
    # Wide and narrow ink groups let the proof read source line numbers without an OCR dependency.
    return f"#{line:03d}   " + "   ".join("MMMM" if line & (1 << bit) else "M" for bit in range(9, -1, -1))


def ink_bands(projection, gap):
    bands = []
    for at, ink in enumerate(projection):
        if ink:
            if bands and at - bands[-1][1] < gap:
                bands[-1][1] = at + 1
            else:
                bands.append([at, at + 1])
    return bands


def code_tile_pixels(image, rect):
    x, y, w, h = rect
    require(match(image.getpixel((x + w - 16, y + 1)), "header")
            and match(image.getpixel((x + w - 16, y - 1)), "background")
            and match(image.getpixel((x - 1, y + h // 2)), "background")
            and match(image.getpixel((x, y + h // 2)), "edge"),
            f"code tile frame moved from {rect}")
    top = y + CODE_BODY_TOP
    bottom = top + (h - CODE_BODY_TOP - 1) // 16 * 16
    mask = image.crop((x + 39, top, x + w - 8, bottom)).getchannel("R").point(CODE_INK)
    rows, tints, bars, gutter_ink = [], [], [], []
    for lo, hi in ink_bands(mask.getprojection()[1], gap=3):
        columns, _ = mask.crop((0, lo, mask.width, hi)).getprojection()
        groups = ink_bands(columns, gap=12)
        # A scroll may clip the first or last glyph band.
        if hi - lo < 6 and (lo < 6 or hi > mask.height - 6):
            continue
        require(len(groups) == 11, f"code row at {top + lo} has {len(groups)} source ink groups")
        line = 0
        for left, right in groups[1:]:
            line = (line << 1) | (right - left >= 15)
        center = top + (lo + hi) // 2
        gutter = image.crop((x + 6, top + lo, x + 37, top + hi)).getchannel("R")
        digits = sum(gutter.histogram()[85:])
        require(digits >= 4, f"no separate line-number ink at source row {line}")
        tint = image.getpixel((x + w - 12, center))
        # Compare the mark with row fill and ignore the tile's dim hairline.
        if min(tint) >= COLORS["body"][0] + 3:
            tints.append(line)
        if max(min(image.getpixel((xx, center))) for xx in range(x + 1, x + 6)) >= max(70, min(tint) + 19):
            bars.append(line)
        rows.append(line)
        gutter_ink.append(digits)
    require(len(rows) >= 11 and rows == list(range(rows[0], rows[0] + len(rows))),
            f"code body has blank or nonconsecutive rows: {rows}")
    expected = [line for line in rows if line in CODE_HIGHLIGHT]
    require(tints == bars == expected, f"expected tint and bar on {expected}, got tint {tints}, bar {bars}")
    return dict(first_line=rows[0], last_line=rows[-1], source_ink=mask.histogram()[255],
                gutter_ink=sum(gutter_ink), tint_lines=tints, bar_lines=bars)


CODE_INK = [0] * 125 + [255] * 131


def code_fallback_pixels(image, rect):
    x, y, w, h = rect
    title = bright_pixels(image, (x + 6, y + 5, x + w - 8, y + TILE_HEADER - 2))
    metadata = bright_pixels(image, (x + 6, y + TILE_HEADER + 1, x + w - 8, y + TILE_HEADER + 38))
    below = bright_pixels(image, (x + 5, y + TILE_HEADER + 38, x + w - 5, y + h - 5))
    require(title >= 15 and metadata >= 35 and not below, f"missing static code metadata at {rect}")
    return dict(title_ink=title, metadata_ink=metadata, unexpected_source_ink=below)


@contextmanager
def code_scroll_watch(window, rect):
    x, y, _, h = rect
    top = y + CODE_BODY_TOP
    bottom = top + (h - CODE_BODY_TOP - 1) // 16 * 16
    metrics = dict(sampled_frames=0, damage_events=0, blank_frames=0, wheel_to_frame_ms=[], stalls_ge_50ms=0)
    with terminal_damage(window, crop=(x + 49, top, x + 128, bottom)) as (damage, capture):
        damage()

        def sample():
            events = damage()
            if not events:
                return None
            metrics["sampled_frames"] += 1
            metrics["damage_events"] += events
            body = capture()
            bands = ink_bands(body.getchannel("R").point(CODE_INK).getprojection()[1], gap=3)
            if (not bands or bands[0][0] > 17 or body.height - bands[-1][1] > 17
                    or any(right[0] - left[1] > 17 for left, right in zip(bands, bands[1:]))):
                metrics["blank_frames"] += 1
                raise AssertionError(f"sampled a gap in code body ink at the window boundary: {bands}")
            return body

        def observe(seconds):
            end = time.monotonic() + seconds
            while time.monotonic() < end:
                sample()
                time.sleep(.002)

        bursts = count()

        def burst(ticks):
            with window.sandbox.child(f"code-wheel-{window.process.pid}-{next(bursts)}", "xdotool",
                                      "click", "--repeat", str(ticks), "--delay", "3", "5",
                                      env=window.env) as (scroll, _):
                end = time.monotonic() + 3
                while scroll.poll() is None:
                    require(time.monotonic() < end, "wheel burst did not finish")
                    sample()
                    time.sleep(.002)
                require(scroll.returncode == 0, "wheel burst failed to dispatch")
            observe(.08)

        def tick(button):
            original = capture()
            started = time.monotonic()
            window.xdo("click", "--delay", 0, button)
            while True:
                body = sample()
                if body is not None and not identical(body, original):
                    latency = elapsed(started)
                    metrics["wheel_to_frame_ms"].append(latency)
                    if latency < 50:
                        return
                if elapsed(started) >= 50:
                    metrics["stalls_ge_50ms"] += 1
                    raise AssertionError(f"no wheel-driven frame within 50 ms while preview was pending: {metrics}")
                time.sleep(.002)

        yield SimpleNamespace(burst=burst, observe=observe, tick=tick, metrics=metrics)


def prove_code(box, viewer, easld, receipt, save):
    root = box.scratch / "code"
    root.mkdir()
    source = [code_source_line(n) for n in range(1, CODE_LINES + 1)]
    (root / "numbered.py").write_text("\n".join(source) + "\n", encoding="utf-8")
    (root / "capped.py").write_text("preview source\n" * 20 + "x" * (1 << 20), encoding="utf-8")
    outside_source = box.scratch / "outside-code.py"
    outside_source.write_text("private code outside the board\n", encoding="utf-8")
    (root / "refused.py").symlink_to(outside_source)
    cards = [card("obj_code_main", "code", CODE_FRAME, 2, 1, path="numbered.py",
                  range=dict(start=76, end=78), anchor=source[CODE_HIGHLIGHT[0] - 1])]
    cards += [card(f"obj_code_{name}", "code", rect, 2, 1, path=f"{name}.py", caption=f"{name} source")
              for name, rect in CODE_FALLBACKS.items()]
    cards.append(card("obj_code_capped", "code", CODE_CAPPED, 2, 1, path="capped.py"))
    cards += [card("obj_fit_origin", "note", (0, 0, 32, 40), 1, 1),
              card("obj_fit_extent", "note", (848, 440, 32, 40), 1, 1)]
    board = seed(box.home, root, cards)
    box.identities[board] = "<code-board>"
    endpoint = box.scratch / "code.sock"
    with ExitStack() as stack:
        daemon = stack.enter_context(box.daemon("code-easld", easld, endpoint, trace_host_reads=True))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "code board did not open")
        preview = rpc(endpoint, "code.preview", board=board, id="obj_code_main")
        start, lines = preview["startLine"], preview["lines"]
        require(preview["totalLines"] == CODE_LINES and start == CODE_HIGHLIGHT[0] - 3
                and (preview["highlightStart"], preview["highlightEnd"]) == CODE_HIGHLIGHT[::2]
                and lines == source[start - 1:start + 199], "daemon did not serve the relocated range and 200 source rows")
        initial_end = start + len(lines) - 1
        for name in CODE_FALLBACKS:
            reply = reply_to(endpoint, "code.preview", board=board, id=f"obj_code_{name}")
            require(reply is not None and reply.get("ok") is False, f"expected host to reject {name}: {reply}")
        capped = rpc(endpoint, "code.preview", board=board, id="obj_code_capped")
        require(capped["truncated"] and capped["totalLines"] == 21, "expected the byte-capped preview")
        display, env = software_display(box, stack)

        def reads():
            log = (box.scratch / "code-easld.log").read_text()
            return [dict(tile=tile, start_line=int(line), max_lines=int(limit), total_lines=int(total),
                         output_rows=int(rows), duration=duration)
                    for tile, line, limit, total, rows, duration in re.findall(
                        r"code\.preview object=obj_code_(\w+) startLine=(\d+) maxLines=(\d+) totalLines=(\d+)"
                        r" output=(\d+) duration=(\S+)", log)]

        modes = (("socket", "--socket", endpoint),
                 ("relay", "--relay", shlex.join(("nc", "-U", "-N", str(endpoint)))))
        for mode, flag, address in modes:
            first = len(reads())
            detail = receipt["code"][mode] = dict(source_lines=CODE_LINES, initial_window=[start, initial_end])
            started = time.monotonic()
            with box.child(f"code-{mode}", viewer, flag, address, "--board", board, "--no-recent",
                           env=env) as (proc, _):
                window = Window(box, display, proc)
                dx, dy = window.width // 2 - 440, window.canvas_height // 2 - 240
                x, y, w, h = rect = translated(CODE_FRAME, (dx, dy))
                inside, outside = (x + w // 2, y + h // 2), (x - 18, y + h // 2)
                move = ("mousemove", "--window", window.id)

                def look(label, *, following=0, first_line=None, last_line=None, fallbacks=False):
                    def check(image):
                        pixels = code_tile_pixels(image, rect)
                        require(pixels["first_line"] > following, f"wheel did not reach beyond line {following}: {pixels}")
                        require(first_line is None or pixels["first_line"] == first_line,
                                f"expected visible line {first_line}: {pixels}")
                        require(last_line is None or pixels["last_line"] == last_line,
                                f"expected last visible line {last_line}: {pixels}")
                        if fallbacks:
                            pixels["fallbacks"] = {name: code_fallback_pixels(image, translated(r, (dx, dy)))
                                                   for name, r in CODE_FALLBACKS.items()}
                        return dict(camera_pan_y=0, **pixels)

                    name = f"code-{mode}-{label}"
                    frame(window, receipt, name, check, started)
                    return receipt["frames"][name]

                def checkpoint_initial():
                    records = reads()[first:]
                    found = {row["tile"]: (row["start_line"], row["output_rows"]) for row in records}
                    require(len(records) == 4 and found == {
                        "main": (start, 200), "missing": (0, 0), "refused": (0, 0), "capped": (1, 21),
                    }, f"expected two successful and two rejected code reads: {records}")

                def wheel(ticks, *, button=5, point=inside):
                    nonlocal started
                    started = time.monotonic()
                    window.xdo(*move, *point, "click", "--repeat", ticks, "--delay", 2, button)

                def sample_idle():
                    with terminal_damage(window) as damage:
                        quiet(proc)
                        damage()
                        return dict(idle(proc.pid, seconds=1), redraws=damage())

                look("initial-highlight", first_line=start, fallbacks=True)
                until("initial live and rejected code reads", proc, checkpoint_initial)
                window.xdo("key", "2")
                quiet(proc)
                cx, cy = window.width // 2, window.canvas_height // 2
                lx, ly = round(cx + (x - cx) / 4), round(cy + (y - cy) / 4)
                require(not bright_pixels(window.capture(), (lx + 2, ly + 2, lx + w // 4 - 2, ly + h // 4 - 2)),
                        "low-detail idle baseline still showed code ink")
                baseline = detail["idle_without_previews"] = sample_idle()
                require(not baseline["redraws"], f"{mode}: low-detail baseline still redrew")
                started = time.monotonic()
                window.xdo("key", "Home")
                look("cached-highlight", first_line=start, fallbacks=True)

                cap_x, cap_y, cap_w, cap_h = cap_rect = translated(CODE_CAPPED, (dx, dy))
                cap_point = (cap_x + cap_w // 2, cap_y + cap_h // 2)
                cap_top = cap_y + CODE_BODY_TOP
                cap_bottom = cap_top + (cap_h - CODE_BODY_TOP - 1) // 16 * 16

                def footer_pixels(image):
                    require(match(image.getpixel((cap_x + cap_w - 16, cap_y + 1)), "header"),
                            "capped tile moved")
                    rows = [image.crop((cap_x + 8, yy, cap_x + cap_w - 8, yy + 16)).getchannel("R")
                            for yy in range(cap_top, cap_bottom, 16)]
                    footers = [i for i, row in enumerate(rows) if 125 <= row.getextrema()[1] <= 0xa3]
                    require(footers == [len(rows) - 1], f"expected a single muted footer at the cap: {footers}")
                    return dict(footer_rows=len(footers), canvas_pan_y=0)

                wheel(20, point=cap_point)
                frame(window, receipt, f"code-{mode}-truncation-footer", footer_pixels, started)
                time.sleep(SETTLE_S)
                capped_before = window.capture()
                wheel(1, point=cap_point)
                quiet(proc)
                require(identical(window.capture(), capped_before), "fresh wheel at the cap moved the tile or canvas")
                detail["truncation"] = dict(cap=cap_rect, footer_rows=1, fresh_wheel_canvas_pan_y=0)
                wheel(1, button=4, point=cap_point)
                quiet(proc)
                cap_body = (cap_x + 8, cap_bottom - 16, cap_x + cap_w - 8, cap_bottom)
                require(window.capture().crop(cap_body).getchannel("R").getextrema()[1] > 0xa3,
                        "reverse wheel did not leave the truncation footer")
                time.sleep(SETTLE_S)

                wheel(1)
                step = look("one-tick", following=start)["first_line"] - start
                time.sleep(SETTLE_S)
                wheel(1, button=4)
                look("before-crossing", first_line=start)
                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo(*move, *inside, "click", "--delay", 12, 5,
                           *move, *outside, "click", "--delay", 12, 5)
                crossing = look("same-burst-outside", first_line=start + 2 * step)["first_line"]

                time.sleep(SETTLE_S)
                window.xdo(*move, *inside)
                with code_scroll_watch(window, rect) as watch:
                    detail["scroll"] = watch.metrics
                    before = reads()[first:]
                    daemon.send_signal(signal.SIGSTOP)
                    try:
                        watch.burst(max(1, (initial_end - 18 - crossing) // step))
                        held = look("cached-while-host-stopped", following=initial_end - 42)["last_line"]
                        require(held <= initial_end and reads()[first:] == before,
                                "paused daemon served an adjacent window")
                        watch.tick(4)
                    finally:
                        daemon.send_signal(signal.SIGCONT)
                    watch.observe(.10)
                    watch.burst(max(24, 96 // step))
                    watch.tick(4)
                require(detail["scroll"]["sampled_frames"] >= 2, "no X11 frames sampled around the window boundary")
                past = look("past-first-window", following=initial_end)
                detail["scroll"].update(wheel_rows_per_tick=step, crossing_first_line=crossing,
                                        held_last_line=held, crossed_initial_last_line=initial_end)
                require(any(row["tile"] == "main" and row["start_line"] > start
                            and row["start_line"] + row["output_rows"] > initial_end for row in reads()[first:]),
                        "host trace has no adjacent code window spanning the boundary")

                wheel(math.ceil((CODE_LINES - past["first_line"]) / step) + 1)
                look("at-eof", last_line=CODE_LINES)
                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo("click", "--delay", 0, 5)

                def handed_off(image):
                    top = next((row for row in range(max(0, y - 192), y)
                                if match(image.getpixel((x + w - 16, row)), "header")), None)
                    require(top is not None and top < y - 2, "fresh wheel at EOF did not pan the canvas")
                    shift = top - (y + 1)
                    require(code_tile_pixels(image, translated(rect, (0, shift)))["last_line"] == CODE_LINES,
                            "edge handoff changed the code offset")
                    return dict(pan_y=shift, last_line=CODE_LINES)

                frame(window, receipt, f"code-{mode}-fresh-eof-pan", handed_off, started)
                resting_reads = reads()[first:]
                resting = detail["idle"] = sample_idle()
                detail["peak_rss_kib"] = peak_rss_kib(proc.pid)
                detail["previews"] = dict(counts={tile: sum(row["tile"] == tile for row in resting_reads)
                                                 for tile in ("main", "capped", *CODE_FALLBACKS)}, trace=resting_reads)
                resting["preview_rpcs"] = len(reads()[first:]) - len(resting_reads)
                require(resting["redraws"] == resting["preview_rpcs"] == 0
                        and resting["cpu_ms"] <= baseline["cpu_ms"] + IDLE_SLACK_MS
                        and resting["slices"] <= baseline["slices"] + IDLE_SLACK_SLICES,
                        f"{mode}: code idle activity exceeded baseline: {resting} vs {baseline}")
                require(detail["peak_rss_kib"] <= PERF_BUDGET["peak_rss_kib"], f"{mode}: exceeded RSS budget")
                require(all(detail["previews"]["counts"][name] == 1 for name in ("capped", *CODE_FALLBACKS)),
                        f"{mode}: repeated or missing code preview requests")
                window.quit()
                save()


def prove_note_link_keys(box, viewer, easld, receipt, save):
    root = box.scratch / "note-links"
    root.mkdir()
    endpoint = box.scratch / "note-links.sock"
    source, selected, target = "obj_links", "obj_selected", "obj_target"
    rects = {source: (0, 0, 360, 240), selected: (480, 0, 400, 220), target: (480, 260, 400, 220)}
    cards = [
        card(source, "note", rects[source], 1, 1, title="Links", markdown=(
            f"[Go to the target](easl:object/{target})\n[Go to the selected note](easl:object/{selected})")),
        card(selected, "note", rects[selected], 2, 1, title="Selected", markdown="Keep this note."),
        card(target, "note", rects[target], 3, 1, title="Target", markdown="Destination."),
    ]
    with ExitStack() as stack:
        stack.enter_context(box.daemon("note-links-easld", easld, endpoint))
        _, env = software_display(box, stack)
        board = seed(box.home, root, cards)
        rpc(endpoint, "board.open", root=str(root))

        def snapshot():
            return fields(rpc(endpoint, "board.get", board=board))

        original = snapshot()
        proc, _ = stack.enter_context(box.child(
            "note-link-keys", viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env))
        window = Window(box, env, proc)
        dx, dy = (window.width - 880) // 2, (window.canvas_height - 480) // 2
        perf = receipt["perf"] = dict(ui_ms={}, input_to_redraw_ms={}, stalls_ge_50ms=0)
        damage = stack.enter_context(terminal_damage(window))

        def dispatch(label, *args):
            damage()
            began = time.monotonic()
            window.xdo(*args)
            while not damage() and elapsed(began) < 50:
                time.sleep(.002)
            ms = perf["input_to_redraw_ms"][label] = elapsed(began)
            perf["stalls_ge_50ms"] += ms >= 50
            require(ms < 50, f"{label}: no redraw within 50 ms ({ms} ms)")

        def sample_idle():
            quiet(proc)
            damage()
            sample = idle(proc.pid)
            return dict(sample, redraws=damage())

        def look(label, picked=None, focus=None, *, keys=()):
            def check(image):
                note_frame_pixels(image, translated(rects[source], (dx, dy)))
                for id in (selected, target):
                    x, y, w, _ = translated(rects[id], (dx, dy))
                    ring = any(match(image.getpixel((x + w // 4, row)), "selected")
                               for row in range(y - 2, y + 3))
                    require(ring == (id == picked), f"{id}: unexpected selection ring ({ring})")
                top = dy + NOTE_BODY_TOP
                focused = [row for row in range(2) if any(match(rgb, "focus") for rgb in image.crop(
                    (dx + 9, top + row * 16, dx + 130, top + (row + 1) * 16)).getdata())]
                require(focused == ([] if focus is None else [focus]), f"unexpected link focus {focused}")
                return dict(selected=picked, focused_link=focus)

            began, cpu = time.monotonic(), ui_cpu_ms(proc.pid)
            if keys:
                dispatch(label, "key", "--delay", 0, *keys)
            image = frame(window, receipt, label, check, began)
            if keys:
                spent = perf["ui_ms"][label] = round(ui_cpu_ms(proc.pid) - cpu, 3)
                require(spent < 50, f"{label}: used {spent} ms of viewer UI CPU")
            return image

        look("note-links-fit")
        window.xdo("mousemove", "--window", window.id, dx + 580, dy + 80, "click", 1)
        picked = look("note-links-selected", selected)
        perf["canvas_idle"] = sample_idle()
        focused = look("note-links-tab", selected, 0, keys=("Tab",))
        rest = perf["link_idle"] = sample_idle()
        base = perf["canvas_idle"]
        require(rest["redraws"] == base["redraws"] == 0
                and rest["cpu_ms"] <= base["cpu_ms"] + IDLE_SLACK_MS
                and rest["slices"] <= base["slices"] + IDLE_SLACK_SLICES,
                f"focused link idle {rest} exceeded canvas idle {base}")

        for key in ("BackSpace", "Delete", "e", "q"):
            window.xdo("key", key)
            quiet(proc)
            require(snapshot() == original, f"{key} changed the host board while a link was focused")
            require(identical(window.capture(), focused), f"{key} acted on the canvas while a link was focused")

        look("note-links-next", selected, 1, keys=("Tab",))
        look("note-links-previous", selected, 0, keys=("shift+Tab",))
        look("note-links-escape", selected, keys=("Escape",))
        require(identical(window.capture(), picked), "Escape changed the canvas selection or camera")
        look("note-links-refocus", selected, 0, keys=("Tab",))
        look("note-links-activate", target, keys=("Return",))
        require(snapshot() == original, "following a note link changed the host board")

        look("note-links-target-refocus", target, 0, keys=("Tab",))
        look("note-links-target-escape", target, keys=("Escape",))
        window.xdo("key", "BackSpace")
        until("canvas Backspace deletes the selected target after Escape", proc, lambda: require(
            {o["id"] for o in snapshot()["objects"]} == {source, selected}, "unexpected objects on the host"))

        look("note-links-before-file-menu", focus=0, keys=("Tab",))
        window.xdo("mousemove", "--window", window.id, 78, window.height - 10)
        dispatch("file-menu-clears-link-focus", "click", "--delay", 0, 1)
        look("file-menu-clears-link-focus")
        window.xdo("mousemove", "--window", window.id, 100, window.canvas_height - 64)
        dispatch("file-menu-new-note", "click", "--delay", 0, 1)
        dispatch("new-note-first-key", "key", "--delay", 0, "n")
        window.xdo("type", "--delay", 0, "ote from File")
        dispatch("save-note-from-file", "key", "--delay", 0, "ctrl+Return")

        def saved():
            notes = [obj for obj in rpc(endpoint, "board.get", board=board)["objects"]
                     if obj["id"] not in {source, selected}]
            require(len(notes) == 1, "File ▸ New Note did not save a note")
            note = notes[0]
            require(note["type"] == "note" and note["props"].get("title") == "note from File",
                    f"the editor lost the first key or saved the wrong note: {note}")

        until("File ▸ New Note saves first key without Escape", proc, saved)
        rest = perf["after_save_idle"] = sample_idle()
        require(rest["redraws"] == 0
                and rest["cpu_ms"] <= base["cpu_ms"] + IDLE_SLACK_MS
                and rest["slices"] <= base["slices"] + IDLE_SLACK_SLICES,
                f"post-save idle {rest} exceeded canvas idle {base}")
        window.quit()
        save()


NOTE_FRAME = (32, 64, 602, 294)
NOTE_SHORT = {"short": (654, 64, 194, 108), "boundary": (654, 190, 194, 252)}
NOTE_OFFSCREEN = (32, 760, *NOTE_FRAME[2:])
NOTE_BODY_TOP = TILE_HEADER + 1 + 6
NOTE_LINES = 58


@contextmanager
def note_read_proxy(path, upstream):
    lock, stop = threading.Lock(), threading.Event()
    requests, failures = [], []
    rpc_count = 0

    class Forward(BaseRequestHandler):
        def handle(self):
            nonlocal rpc_count
            client = self.request
            with socket.socket(socket.AF_UNIX) as host:
                try:
                    host.settimeout(1)
                    host.connect(str(upstream))
                    client.settimeout(1)
                    peers = {client: host, host: client}
                    incoming = bytearray()
                    while not stop.is_set():
                        for source in select.select(list(peers), [], [], .08)[0]:
                            data = source.recv(65536)
                            if not data:
                                if source is host:
                                    return
                                del peers[client]
                                host.shutdown(socket.SHUT_WR)
                                continue
                            if source is client:
                                incoming.extend(data)
                                while (end := incoming.find(b"\n")) >= 0:
                                    payload = json.loads(incoming[:end])
                                    del incoming[:end + 1]
                                    with lock:
                                        rpc_count += 1
                                        if payload["method"] == "object.get":
                                            requests.append(payload["params"])
                            peers[source].sendall(data)
                except (BrokenPipeError, ConnectionResetError):
                    return
                except (OSError, ValueError, KeyError) as error:
                    with lock:
                        failures.append(str(error))

    def reads(board, ids):
        with lock:
            require(not failures, f"note read proxy failed: {failures}")
            found = list(requests)
        # Every object.get counts: one for another board or an object outside the fixture fails too.
        require(all(req.get("board") == board for req in found), f"unscoped note reads: {found}")
        require(all(req.get("id") in ids.values() for req in found), f"unexpected note reads: {found}")
        return {tile: sum(req["id"] == id for req in found) for tile, id in ids.items()}

    def total():
        with lock:
            return rpc_count

    with ExitStack() as stack:
        with interrupts:
            server = stack.enter_context(ThreadingUnixStreamServer(str(path), Forward))
            path.chmod(0o600)
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .08})

            def close():
                with interrupts:
                    stop.set()
                    server.shutdown()
                    thread.join()

            thread.start()
            stack.callback(close)
        yield reads, total


def note_source(last=NOTE_LINES):
    source = ["# HHHHHHHHHHHH", "HHHHHHHHHHHH", "", "- MMMMMMMM", "7. MMMMMMMM",
              "> QQQQQQQQ", "---", "```text"]
    source.extend(("\t" if number % 2 == 0 else "") + code_source_line(number)
                  for number in range(1, NOTE_LINES))
    return "\n".join([*source, "\t" + code_source_line(last), "```"])


def note_frame_pixels(image, rect):
    x, y, w, h = rect
    require(match(image.getpixel((x + w - 16, y + 1)), "header")
            and match(image.getpixel((x + w - 16, y - 1)), "background")
            and match(image.getpixel((x - 1, y + h // 2)), "background")
            and match(image.getpixel((x, y + h // 2)), "edge"),
            f"note tile frame moved from {rect}")


def note_row_pixels(image, rect, *, styled=False):
    note_frame_pixels(image, rect)
    x, y, w, h = rect
    top = y + NOTE_BODY_TOP
    bottom = top + (h - NOTE_BODY_TOP - 1) // 16 * 16
    body = image.crop((x + 2, top, x + w - 8, bottom))
    rows, earlier, numbers, leading = [], [], [], []
    for index, yy in enumerate(range(0, body.height, 16)):
        row = body.crop((0, yy, body.width, yy + 16))
        mask = row.getchannel("R").point(CODE_INK)
        columns, _ = mask.getprojection()
        groups = ink_bands(columns, gap=12)
        rows.append((row, mask, columns))
        if len(groups) == 11:
            number = 0
            for left, right in groups[1:]:
                number = (number << 1) | (right - left >= 15)
            numbers.append(number)
            leading.append(groups[0][0])
        elif groups:
            earlier.append(index)
    require(numbers, "no readable fenced source rows")
    require(numbers[:-1] == list(range(numbers[0], numbers[0] + len(numbers) - 1)),
            f"nonconsecutive fenced rows: {numbers}")
    require(not bright_pixels(image, (x + 6, bottom, x + w - 16, y + h - 1)),
            "note drew part of another row at the bottom")
    stats = dict(first_line=numbers[0], last_line=numbers[-1], source_rows=len(numbers))
    if styled:
        require(numbers[:2] == [1, 2] and numbers[-1] >= 8 and len(earlier) == 5,
                f"expected a heading, paragraph, two lists and a quote before the fenced source: {earlier}, {numbers}")
        heading, prose, bullet, ordered, quote = (rows[index] for index in earlier)
        peak = lambda row: row[0].getchannel("R").getextrema()[1]
        head_ink = heading[1].histogram()[255]
        prose_ink = prose[1].histogram()[255]
        require(peak(heading) > peak(prose) and head_ink > prose_ink,
                f"heading did not stand out from the same paragraph text: {head_ink}, {prose_ink}")
        markers = [ink_bands(row[2], gap=4) for row in (bullet, ordered)]
        require(all(len(mark) >= 2 and mark[-1][1] - mark[0][1] > 35 for mark in markers)
                and markers[1][-2][1] - markers[1][0][0] > markers[0][-2][1] - markers[0][0][0],
                f"expected separate bullet and number marks: {markers}")
        quote_left = quote[1].getbbox()[0]
        accent = [quote[0].getpixel((xx, yy)) for xx in range(quote_left)
                  for yy in range(quote[0].height)]
        accent_ink = sum(max(rgb) == min(rgb) and rgb[0] > COLORS["body"][0] + 8 for rgb in accent)
        require(accent_ink >= 8, "no neutral quote accent to the left of the quote")
        rule = sum(1 for row, mask, _ in rows[earlier[-1] + 1:] if not mask.getbbox()
                   for yy in range(16)
                   if sum(max(rgb) == min(rgb) and rgb[0] > COLORS["body"][0] + 8
                          for rgb in row.crop((20, yy, row.width - 20, yy + 1)).getdata()) >= row.width * .8)
        require(1 <= rule <= 2, f"expected a thin rule across the body, found {rule} pixel rows")
        code_strip = next(row.getpixel((row.width - 16, 8)) for row, mask, columns in rows
                          if len(ink_bands(columns, gap=12)) == 11)
        require(max(code_strip) == min(code_strip) and code_strip[0] < COLORS["body"][0],
                f"fenced code has no darker neutral strip: {code_strip}")
        indent = leading[1] - leading[0]
        require(20 <= indent <= 34, f"fenced tab did not indent the text: {indent}px")
        stats.update(heading_ink=head_ink, paragraph_ink=prose_ink, list_markers=len(markers),
                     quote_accent_pixels=accent_ink, rule_rows=rule, code_strip_rgb=code_strip,
                     fenced_tab_indent_px=indent)
    return stats


def note_wheel_frame(window, rect, button, metrics):
    x, y, w, h = rect
    crop = (x + 6, y + NOTE_BODY_TOP, x + w - 20, y + h - 2)
    with terminal_damage(window, crop=crop) as (damage, capture):
        original = capture()
        damage()
        started = time.monotonic()
        window.xdo("click", "--delay", 0, button)
        while True:
            events = damage()
            metrics["wheel_damage_events"] += events
            changed = events and not identical(original, capture())
            ms = elapsed(started)
            if changed:
                metrics["wheel_to_frame_ms"].append(ms)
                metrics["max_wheel_to_frame_ms"] = max(metrics["wheel_to_frame_ms"])
                if ms < 50:
                    return
            if ms >= 50:
                metrics["stalls_ge_50ms"] += 1
                raise AssertionError(f"no changed note frame within 50 ms of wheel input: {metrics}")
            time.sleep(.002)


def prove_note_tiles(box, viewer, easld, receipt, save):
    markdown = note_source()
    edited = note_source(NOTE_LINES + 128)
    require(markdown.index(code_source_line(8)) > 400 and len(markdown.splitlines()) > 40
            and markdown[:400] == edited[:400],
            "the edited fixture must change only content after the daemon preview")
    shorts = {"short": "A short note on the canvas.",
              "boundary": ("Boundary notes are fully here. " * 16)[:399] + "…"}
    frames = dict(main=NOTE_FRAME, **NOTE_SHORT)
    endpoint = box.scratch / "note-host.sock"
    with ExitStack() as stack:
        stack.enter_context(box.daemon("note-easld", easld, endpoint))
        display, env = software_display(box, stack)
        for mode in ("socket", "relay"):
            root = box.scratch / f"note-{mode}"
            root.mkdir()
            ids = {name: f"obj_p17_{name}" for name in frames}
            cards = [card(ids[name], "note", rect, 2, 1, title=name, markdown=shorts.get(name, markdown))
                     for name, rect in frames.items()]
            cards += [card("obj_p17_origin", "note", (0, 0, 32, 40), 1, 1),
                      card("obj_p17_extent", "note", (848, 440, 32, 40), 1, 1)]
            board = seed(box.home, root, cards)
            box.identities[board] = f"<note-{mode}-board>"
            require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "note board did not open")
            listed = {obj["id"]: obj.get("props", {}).get("markdown")
                      for obj in rpc(endpoint, "board.get", board=board)["objects"]}
            require(listed[ids["main"]] == markdown[:400] + "…" and len(shorts["boundary"]) == 400
                    and all(listed[ids[name]] == source for name, source in shorts.items()),
                    "board.get did not truncate only the long note")
            proxy = box.scratch / f"note-{mode}.sock"
            access = (("--socket", proxy) if mode == "socket" else
                      ("--relay", shlex.join(("nc", "-U", "-N", str(proxy)))))
            detail = receipt["note_tiles"][mode] = dict(
                markdown_chars=len(markdown), markdown_lines=len(markdown.splitlines()),
                short_chars={name: len(source) for name, source in shorts.items()},
                wheel_to_frame_ms=[], wheel_damage_events=0, stalls_ge_50ms=0)
            started = time.monotonic()
            with note_read_proxy(proxy, endpoint) as (reads, total_rpcs), box.child(
                    f"note-{mode}", viewer, *access, "--board", board, "--no-recent", env=env) as (proc, _):
                window = Window(box, display, proc)
                dx, dy = window.width // 2 - 440, window.canvas_height // 2 - 240
                x, y, w, h = rect = translated(NOTE_FRAME, (dx, dy))
                inside, outside = (x + w // 2, y + h // 2), (x - 18, y + h // 2)
                move = ("mousemove", "--window", window.id)
                expected = dict(main=1, short=0, boundary=0)

                def look(label, *, last=None, styled=False, shift=0):
                    def pixels(image):
                        result = note_row_pixels(image, translated(rect, (0, shift)), styled=styled)
                        require(last is None or result["last_line"] == last,
                                f"wanted visible source row {last}, got {result}")
                        if styled:
                            for name, original in NOTE_SHORT.items():
                                sx, sy, sw, sh = where = translated(original, (dx, dy))
                                note_frame_pixels(image, where)
                                ink = bright_pixels(image, (sx + 6, sy + NOTE_BODY_TOP, sx + sw - 8, sy + sh - 2))
                                require(ink >= 20, f"{name} note is not readable")
                                result[f"{name}_ink"] = ink
                        return dict(canvas_pan_y=shift, **result)

                    name = f"note-{mode}-{label}"
                    frame(window, receipt, name, pixels, started)
                    return receipt["frames"][name]

                def checkpoint(label):
                    actual = reads(board, ids)
                    require(actual == expected, f"{mode}: {label} note reads {actual}, expected {expected}")
                    detail[label] = actual
                    detail["note_rpcs_total"] = sum(actual.values())

                first = look("structured", styled=True)["last_line"]
                checkpoint("initial_reads")

                require(NOTE_OFFSCREEN[1] + dy >= window.canvas_height, "the offscreen fixture is already visible")
                remote = rpc(endpoint, "object.create", board=board, type="note",
                             frame=dict(zip("xywh", NOTE_OFFSCREEN)), props=dict(title="Offscreen", markdown=markdown))
                ids["offscreen"] = remote["object"]["id"]
                expected["offscreen"] = 0
                quiet(proc)
                window.xdo(*move, *inside)
                quiet(proc)
                started = time.monotonic()
                note_wheel_frame(window, rect, 5, detail)
                step = look("down")["last_line"] - first
                require(step > 0, f"wheel down did not advance the displayed source rows: {step}")
                time.sleep(SETTLE_S)
                started = time.monotonic()
                note_wheel_frame(window, rect, 4, detail)
                look("up", last=first, styled=True)
                for _ in range(3):
                    for button in (5, 4):
                        time.sleep(SETTLE_S)
                        note_wheel_frame(window, rect, button, detail)

                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo(*move, *inside, "click", "--delay", 12, 5,
                           *move, *outside, "click", "--delay", 12, 5)
                crossing = look("same-burst-outside", last=first + 2 * step)
                detail.update(wheel_rows_per_tick=step, crossing_last_line=crossing["last_line"])

                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo(*move, *inside, "click", "--repeat", NOTE_LINES + 2, "--delay", 2, 5)
                deep = look("bottom", last=NOTE_LINES)
                require(deep["first_line"] > 40 and deep["source_rows"] == NOTE_LINES - deep["first_line"] + 1,
                        f"the bottom did not show the complete deep source window: {deep}")
                checkpoint("scrolled_reads")

                started = time.monotonic()
                update = rpc(endpoint, "object.update", board=board, id=ids["main"], rev=1, props=dict(markdown=edited))
                revision = update["object"]["rev"]
                require(revision > 1, f"the live note edit did not advance its revision: {revision}")
                detail["edit_rev"] = revision
                end_line = NOTE_LINES + 128
                after = look("edited-beyond-preview", last=end_line)
                require(after["first_line"] == deep["first_line"], "live edit lost the note scroll position")
                expected["main"] = 2
                checkpoint("edited_reads")

                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo("click", "--delay", 0, 5)

                def handed_off(image):
                    top = next((row for row in range(max(0, y - 192), y)
                                if match(image.getpixel((x + w - 16, row)), "header")), None)
                    require(top is not None, "fresh wheel at the bottom did not pan the canvas")
                    shift = top - (y + 1)
                    current = note_row_pixels(image, translated(rect, (0, shift)))
                    require(current["first_line"] == deep["first_line"] and current["last_line"] == end_line,
                            "fresh edge handoff changed the note scroll position")
                    return dict(canvas_pan_y=shift, **current)

                name = f"note-{mode}-fresh-bottom-pan"
                frame(window, receipt, name, handed_off, started)
                pan = receipt["frames"][name]["canvas_pan_y"]
                quiet(proc)
                with terminal_damage(window) as damage:
                    damage()
                    before = reads(board, ids)
                    total_before = total_rpcs()
                    rest = idle(proc.pid, seconds=1)
                    rest.update(redraws=damage(), rpcs=total_rpcs() - total_before,
                                note_rpcs=sum(reads(board, ids).values()) - sum(before.values()))
                detail["idle"] = rest
                require(rest["redraws"] == rest["rpcs"] == rest["note_rpcs"] == 0,
                        f"{mode}: note tiles did work at idle: {rest}")
                checkpoint("idle_reads")

                started = time.monotonic()
                travel = 520
                window.drag((window.width - 20, 560), (window.width - 20, 560 - travel))
                shown = translated(NOTE_OFFSCREEN, (dx, dy + pan - travel))
                frame(window, receipt, f"note-{mode}-now-in-viewport",
                      lambda image: note_row_pixels(image, shown, styled=True), started)
                expected["offscreen"] = 1
                checkpoint("visible_reads")
                window.quit()
                save()


CHANGES_FRAME = (32, 64, 602, 270)
CHANGES_OFFSCREEN = (32, 760, 602, 270)
# The rows begin under the title and a strip that says what is compared.
CHANGES_BODY_TOP = TILE_HEADER + 1 + 28
CHANGES_ROW = {"file": 28, "hunk": 24}
CHANGES_LINES = 400
# Each tenth line is replaced by the line 512 later, so a row's number says whether it was removed or added.
CHANGES_EDITED = 512
CHANGES_BG = {"file": "header", "hunk": "header", "added": "diff_added", "removed": "diff_removed", "context": "body"}


def changes_source(edited=(), first=False):
    lines = [code_source_line(n + CHANGES_EDITED if n in edited or (first and n == 1) else n)
             for n in range(1, CHANGES_LINES + 1)]
    return "\n".join(lines) + "\n"


def changes_git(box, root, *args):
    env = dict(box.env, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
    done = box.run("git", "-c", "user.name=proof", "-c", "user.email=proof@example.invalid",
                   "-c", "init.defaultBranch=main", "-C", str(root), *args, env=env)
    require(done.returncode == 0, f"git {args}: {done.stderr.decode(errors='replace')}")
    return done.stdout.decode()


def changes_expected(box, root):
    """The rows the tile must show of the diff that git prints for its props: the file's name, then each hunk's place
    and lines, with the number in each line and how far down the row begins."""
    text = changes_git(box, root, "diff", "--no-ext-diff", "--no-textconv", "--color=never", "--no-relative", "-M",
                       "-U3", "--src-prefix=a/", "--dst-prefix=b/", "HEAD", "--", "diffed.txt")
    rows, top = [], 0

    def add(kind, number=None):
        nonlocal top
        rows.append(dict(kind=kind, number=number, top=top))
        top += CHANGES_ROW.get(kind, 16)

    add("file")
    for line in text[text.index("\n@@ ") + 1:].splitlines():
        kind = "hunk" if line.startswith("@@ ") else {"+": "added", "-": "removed", " ": "context"}[line[0]]
        add(kind, None if kind == "hunk" else int(line[2:5]))
    return rows


def changes_length(rows):
    return rows[-1]["top"] + CHANGES_ROW.get(rows[-1]["kind"], 16)


def changes_tile_pixels(image, rect, expected):
    x, y, w, h = rect
    require(match(image.getpixel((x + w - 16, y + 1)), "header")
            and match(image.getpixel((x + w - 16, y - 1)), "background")
            and match(image.getpixel((x - 1, y + h // 2)), "background")
            and match(image.getpixel((x, y + h // 2)), "edge"),
            f"changes tile frame moved from {rect}")
    top, page = y + CHANGES_BODY_TOP, h - 1 - CHANGES_BODY_TOP
    column = [next((name for name in set(CHANGES_BG.values()) if match(image.getpixel((x + w - 12, top + at)), name)), None)
              for at in range(page)]
    # The file's name stays over the rows that scroll under it.
    require(set(column[2:26]) == {"header"}, f"the file's name is not at the top: {column[:28]}")
    numbers = {}

    def number(at):
        if at not in numbers:
            # The text begins after two numbers of three digits and the sign.
            mask = image.crop((x + 74, top + at, x + w - 14, top + at + 16)).getchannel("R").point(CODE_INK)
            groups = ink_bands(mask.getprojection()[0], gap=12)
            numbers[at] = sum((right - left >= 15) << bit for bit, (left, right) in zip(range(9, -1, -1), groups[1:])) \
                if len(groups) == 11 else None
        return numbers[at]

    def shows(offset):
        for row in expected[1:]:
            at, height = row["top"] - offset, CHANGES_ROW.get(row["kind"], 16)
            if at < 28 or at + height > page:
                continue
            if {column[at + 1], column[at + height - 2]} != {CHANGES_BG[row["kind"]]} or number(at) != row["number"]:
                return False
        return True

    limit = changes_length(expected) - page
    offsets = [offset for offset in sorted({*range(0, limit, 4), limit}) if shows(offset)]
    require(len(offsets) == 1, f"the changes rows match the diff at {offsets}: {column}, {numbers}")
    offset = offsets[0]
    shown = [n for n, row in enumerate(expected) if row["top"] < offset + page and
             row["top"] + CHANGES_ROW.get(row["kind"], 16) > offset]
    kinds = {kind: sum(expected[n]["kind"] == kind for n in shown) for kind in ("file", "hunk", "added", "removed", "context")}
    return dict(offset=offset, at_end=offset == limit, **kinds)


def changes_fallback_pixels(image, rect):
    x, y, w, h = rect
    rows = [image.getpixel((x + w - 12, y + CHANGES_BODY_TOP + 8 + 16 * i)) for i in range((h - CHANGES_BODY_TOP) // 16)]
    require(all(match(rgb, "body") for rgb in rows), f"older host still painted diff rows: {rows}")
    metadata = bright_pixels(image, (x + 6, y + TILE_HEADER + 1, x + w - 8, y + TILE_HEADER + 40))
    below = bright_pixels(image, (x + 5, y + TILE_HEADER + 40, x + w - 5, y + h - 5))
    require(metadata >= 35 and not below, f"expected only the static against and paths lines: {metadata}, {below}")
    return dict(metadata_ink=metadata, unexpected_ink=below)


@contextmanager
def changes_proxy(path, upstream, *, refuse=False, trace=None):
    """A Unix socket in front of the host that records each changes.preview and counts every request; with `refuse`, it
    answers changes.preview as a host from before the method does, and passes on everything else."""
    lock, stop = threading.Lock(), threading.Event()
    requests, failures = [], []
    rpc_count = 0

    class Forward(BaseRequestHandler):
        def handle(self):
            nonlocal rpc_count
            client = self.request
            with socket.socket(socket.AF_UNIX) as host:
                try:
                    host.settimeout(1)
                    host.connect(str(upstream))
                    client.settimeout(1)
                    peers = {client: host, host: client}
                    incoming = bytearray()
                    while not stop.is_set():
                        for source in select.select(list(peers), [], [], .08)[0]:
                            data = source.recv(65536)
                            if not data:
                                if source is host:
                                    return
                                del peers[client]
                                host.shutdown(socket.SHUT_WR)
                                continue
                            if source is host:
                                client.sendall(data)
                                continue
                            incoming.extend(data)
                            while (end := incoming.find(b"\n")) >= 0:
                                line = bytes(incoming[:end + 1])
                                del incoming[:end + 1]
                                payload = json.loads(line)
                                with lock:
                                    rpc_count += 1
                                    if trace is not None:
                                        trace.append(payload)
                                    if payload["method"] == "changes.preview":
                                        requests.append(payload["params"])
                                if refuse and payload["method"] == "changes.preview":
                                    client.sendall(json.dumps(dict(id=payload["id"], ok=False, error=dict(
                                        code="invalid_params", message="unknown method changes.preview"))).encode() + b"\n")
                                else:
                                    host.sendall(line)
                except (BrokenPipeError, ConnectionResetError):
                    return
                except (OSError, ValueError, KeyError) as error:
                    with lock:
                        failures.append(str(error))

    def reads(board, ids):
        with lock:
            require(not failures, f"changes proxy failed: {failures}")
            found = list(requests)
        require(all(req.get("board") == board and req.get("opening") and req.get("rev") for req in found),
                f"unscoped changes reads: {found}")
        require(all(req.get("id") in ids.values() for req in found), f"unexpected changes reads: {found}")
        return {tile: sum(req["id"] == id for req in found) for tile, id in ids.items()}

    def total():
        with lock:
            return rpc_count

    with ExitStack() as stack:
        with interrupts:
            server = stack.enter_context(ThreadingUnixStreamServer(str(path), Forward))
            path.chmod(0o600)
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .08})

            def close():
                with interrupts:
                    stop.set()
                    server.shutdown()
                    thread.join()

            thread.start()
            stack.callback(close)
        yield reads, total


def changes_wheel_frame(window, rect, button, metrics):
    x, y, w, h = rect
    crop = (x + 18, y + CHANGES_BODY_TOP, x + w - 14, y + h - 2)
    with terminal_damage(window, crop=crop) as (damage, capture):
        original = capture()
        damage()
        started = time.monotonic()
        window.xdo("click", "--delay", 0, button)
        while True:
            events = damage()
            metrics["wheel_damage_events"] += events
            changed = events and not identical(original, capture())
            ms = elapsed(started)
            if changed:
                metrics["wheel_to_frame_ms"].append(ms)
                metrics["max_wheel_to_frame_ms"] = max(metrics["wheel_to_frame_ms"])
                if ms < 50:
                    return
            if ms >= 50:
                metrics["stalls_ge_50ms"] += 1
                raise AssertionError(f"no changed diff frame within 50 ms of wheel input: {metrics}")
            time.sleep(.002)


def prove_changes_tiles(box, viewer, easld, receipt, save):
    endpoint = box.scratch / "changes-host.sock"
    with ExitStack() as stack:
        stack.enter_context(box.daemon("changes-easld", easld, endpoint))
        display, env = software_display(box, stack)
        for mode in ("socket", "relay"):
            root = box.scratch / f"changes-{mode}"
            root.mkdir()
            (root / "diffed.txt").write_text(changes_source(), encoding="utf-8")
            changes_git(box, root, "init", "-q")
            changes_git(box, root, "add", "diffed.txt")
            changes_git(box, root, "commit", "-q", "-m", "base")
            edited = set(range(10, CHANGES_LINES + 1, 10))
            (root / "diffed.txt").write_text(changes_source(edited), encoding="utf-8")
            expected = changes_expected(box, root)
            # The file, then a hunk of three context rows each side of each edit, none after the last line.
            require(len(expected) == 1 + 40 * 9 - 3, f"unexpected fixture diff of {len(expected)} rows")
            board = rpc(endpoint, "board.open", root=str(root))["board"]
            box.identities[board] = f"<changes-{mode}-board>"

            def create(kind, frame, **props):
                props, scope = setup_scope(kind, props)
                created = rpc(endpoint, "object.create", board=board, type=kind, frame=dict(zip("xywh", frame)),
                              overlap="allow", props=props, **scope)
                return created["object"]

            create("note", (0, 0, 32, 40))
            create("note", (848, 440, 32, 40))
            main = create("changes", CHANGES_FRAME, title="Diff", paths=["diffed.txt"])
            ids = dict(main=main["id"])
            proxy = box.scratch / f"changes-{mode}.sock"
            access = (("--socket", proxy) if mode == "socket" else
                      ("--relay", shlex.join(("nc", "-U", "-N", str(proxy)))))
            detail = receipt["changes_tiles"][mode] = dict(
                diff_rows=len(expected), wheel_to_frame_ms=[], wheel_damage_events=0, stalls_ge_50ms=0)
            started = time.monotonic()
            with changes_proxy(proxy, endpoint) as (reads, total_rpcs), box.child(
                    f"changes-{mode}", viewer, *access, "--board", board, "--no-recent", env=env) as (proc, _):
                window = Window(box, display, proc)
                zoom, *delta = PerfBoard(rpc(endpoint, "board.get", board=board)["objects"]).fit(window)
                require(zoom == 1, f"the board opens at {zoom}")
                dx, dy = map(round, delta)
                x, y, w, h = rect = translated(CHANGES_FRAME, (dx, dy))
                inside, outside = (x + w // 2, y + h // 2), (x - 18, y + h // 2)
                move = ("mousemove", "--window", window.id)
                # Over a socket the viewer asks git itself. A relay leads only to the host, which gives the
                # diff out in parts of 200 rows.
                parts = 0 if mode == "socket" else 2
                wanted = dict(main=parts)

                def look(label, *, offset=None, at_end=False, rows=expected, shift=0):
                    def pixels(image):
                        result = changes_tile_pixels(image, translated(rect, (0, shift)), rows)
                        require(offset is None or result["offset"] == offset, f"wanted {offset} px scrolled: {result}")
                        require(result["at_end"] or not at_end, f"wanted the end: {result}")
                        return dict(canvas_pan_y=shift, **result)

                    name = f"changes-{mode}-{label}"
                    frame(window, receipt, name, pixels, started)
                    return receipt["frames"][name]

                def checkpoint(label):
                    actual = reads(board, ids)
                    require(actual == wanted, f"{mode}: {label} changes reads {actual}, expected {wanted}")
                    detail[label] = actual

                initial = look("initial", offset=0)
                require(initial["file"] == 1 and initial["added"] and initial["removed"] and initial["context"],
                        f"the first rows lack a file header, additions, removals or context: {initial}")
                checkpoint("initial_reads")

                require(CHANGES_OFFSCREEN[1] + dy >= window.canvas_height, "the offscreen fixture is already visible")
                ids["offscreen"] = create("changes", CHANGES_OFFSCREEN, title="Offscreen", paths=["diffed.txt"])["id"]
                wanted["offscreen"] = 0
                quiet(proc)
                checkpoint("offscreen_reads")
                window.xdo(*move, *inside)
                quiet(proc)
                started = time.monotonic()
                changes_wheel_frame(window, rect, 5, detail)
                step = look("down")["offset"]
                require(step > 0, f"wheel down did not scroll the diff: {step}")
                for _ in range(4):
                    for button in (5, 4):
                        time.sleep(SETTLE_S)
                        changes_wheel_frame(window, rect, button, detail)
                time.sleep(SETTLE_S)
                started = time.monotonic()
                changes_wheel_frame(window, rect, 4, detail)
                look("up", offset=0)

                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo(*move, *inside, "click", "--delay", 12, 5, *move, *outside, "click", "--delay", 12, 5)
                look("same-burst-outside", offset=2 * step)
                detail.update(wheel_px_per_tick=step)

                time.sleep(SETTLE_S)
                started = time.monotonic()
                ticks = changes_length(expected) // step + 2
                window.xdo(*move, *inside, "click", "--repeat", ticks, "--delay", 2, 5)
                bottom = look("bottom", at_end=True)
                checkpoint("scrolled_reads")
                detail["bottom_offset"] = bottom["offset"]

                time.sleep(SETTLE_S)
                started = time.monotonic()
                window.xdo("click", "--delay", 0, 5)

                def handed_off(image):
                    top = next((row for row in range(max(0, y - 192), y)
                                if match(image.getpixel((x + w - 16, row)), "header")), None)
                    require(top is not None, "fresh wheel at the diff's end did not pan the canvas")
                    shift = top - (y + 1)
                    current = changes_tile_pixels(image, translated(rect, (0, shift)), expected)
                    require(current["at_end"], "edge handoff scrolled the diff")
                    return dict(canvas_pan_y=shift, **current)

                name = f"changes-{mode}-fresh-bottom-pan"
                frame(window, receipt, name, handed_off, started)
                pan = receipt["frames"][name]["canvas_pan_y"]
                quiet(proc)
                with terminal_damage(window) as damage:
                    damage()
                    before = reads(board, ids)
                    total_before = total_rpcs()
                    rest = idle(proc.pid, seconds=1)
                    rest.update(redraws=damage(), rpcs=total_rpcs() - total_before,
                                changes_rpcs=sum(reads(board, ids).values()) - sum(before.values()))
                detail["idle"] = rest
                require(rest["redraws"] == rest["rpcs"] == rest["changes_rpcs"] == 0,
                        f"{mode}: changes tiles did work at idle: {rest}")
                checkpoint("idle_reads")

                (root / "diffed.txt").write_text(changes_source(edited, first=True), encoding="utf-8")
                revised = changes_expected(box, root)
                require(revised[1]["kind"] == "hunk" and revised[2]["number"] == 1
                        and revised[3]["number"] == 1 + CHANGES_EDITED, "the edit must open a new first hunk")
                started = time.monotonic()
                update = rpc(endpoint, "object.update", board=board, id=ids["main"], rev=main["rev"],
                             props=dict(title="Diff v2"))
                detail["edit_rev"] = update["object"]["rev"]
                # The line at the top stays there, and so the end does.
                look("revised", at_end=True, rows=revised, shift=pan)
                wanted["main"] += parts
                checkpoint("revised_reads")

                started = time.monotonic()
                # To 100 px down the board, clear of the Prompt.
                travel = CHANGES_OFFSCREEN[1] + dy + pan - 100
                for part in (travel // 2, travel - travel // 2):
                    window.drag((window.width - 20, 560), (window.width - 20, 560 - part))
                shown = translated(CHANGES_OFFSCREEN, (dx, dy + pan - travel))
                frame(window, receipt, f"changes-{mode}-now-in-viewport",
                      lambda image: changes_tile_pixels(image, shown, revised), started)
                wanted["offscreen"] = parts
                checkpoint("visible_reads")

                # The number of the last line, whose file and hunk begin far above.
                sx, sy, _, sh = shown
                target = sx + 24, sy + sh - 1 - 8
                window.xdo(*move, *target, "click", "--repeat", changes_length(revised) // step + 2, "--delay", 2, 5)
                def scrolled_to_click():
                    result = changes_tile_pixels(window.capture(), shown, revised)
                    require(result["at_end"], f"not at the last addition: {result}")
                until("last addition is visible", proc, scrolled_to_click)
                window.xdo(*move, *target, "click", 1)

                def opened_code():
                    objects = rpc(endpoint, "board.get", board=board)["objects"]
                    code = [tile for tile in objects if tile["type"] == "code"]
                    require(len(code) == 1, f"diff row did not open a Code tile: {code}")
                    props = code[0]["props"]
                    require(props["path"] == os.path.realpath(root / "diffed.txt")
                            and props["range"] == {"start": CHANGES_LINES, "end": CHANGES_LINES},
                            f"wrong diff row destination: {props}")
                    return code[0]["id"]

                code_id = until("clicking the last addition opens its Code tile", proc, opened_code)
                detail["opened_line"] = CHANGES_LINES
                rpc(endpoint, "object.delete", board=board, id=code_id)
                detail["peak_rss_kib"] = peak_rss_kib(proc.pid)
                window.quit()
            save()
            # The next viewer fits the board as the first one did.
            rpc(endpoint, "object.delete", board=board, id=ids["offscreen"])

            if mode == "socket":
                rpc(endpoint, "board.close", board=board)
                continue
            # A host from before changes.preview: one refused read, then the static against and paths lines for good.
            legacy = box.scratch / f"changes-{mode}-legacy.sock"
            access = "--relay", shlex.join(("nc", "-U", "-N", str(legacy)))
            fallback = detail["older_host"] = {}
            started = time.monotonic()
            with changes_proxy(legacy, endpoint, refuse=True) as (reads, total_rpcs), box.child(
                    f"changes-{mode}-legacy", viewer, *access, "--board", board, "--no-recent", env=env) as (proc, _):
                window = Window(box, display, proc)
                name = f"changes-{mode}-older-host-fallback"
                until("the refused read", proc, lambda: require(reads(board, ids) == dict(main=1, offscreen=0),
                                                                f"{reads(board, ids)}"))
                frame(window, receipt, name, lambda image: changes_fallback_pixels(image, rect), started)
                quiet(proc)
                with terminal_damage(window) as damage:
                    damage()
                    total_before = total_rpcs()
                    rest = idle(proc.pid, seconds=1)
                    rest.update(redraws=damage(), rpcs=total_rpcs() - total_before)
                require(rest["redraws"] == rest["rpcs"] == 0, f"{mode}: older-host fallback did work at idle: {rest}")
                require(reads(board, ids) == dict(main=1, offscreen=0), "the fallback retried changes.preview")
                fallback.update(reads=reads(board, ids), idle=rest)
                window.quit()
            save()
            rpc(endpoint, "board.close", board=board)


@contextmanager
def snapshot_drawer(endpoint, board, tiles, colors, hold, seen):
    schema = (Path(__file__).resolve().parents[3] / "schema/easl-api.json").read_bytes()
    stop, failures = threading.Event(), []
    with socket.socket(socket.AF_UNIX) as client, client.makefile("rb") as wire:
        def send(message):
            client.sendall(json.dumps(message).encode() + b"\n")

        def serve():
            try:
                for line in wire:
                    req = json.loads(line)
                    params = req["params"]
                    target, scale = params["target"], params["scale"]
                    require(req["method"] == "view.render" and params["board"] == board
                            and params["inline"] and params["format"] == "png" and "out" not in params,
                            f"unexpected snapshot request: {req}")
                    kind, (x, y, w, h) = tiles[target]
                    width, height = round(w * scale), round(h * scale)
                    require(0 < width <= 512 and 0 < height <= 512, f"unbounded snapshot: {width}x{height}")
                    color = colors[target]
                    seen.append(dict(target=target, at=time.monotonic(), size=(width, height), color=color))
                    require(hold.wait(timeout=6), "proof did not release the renderer")
                    if stop.is_set():
                        return
                    if color is None:
                        send(dict(id=req["id"], ok=False, error=dict(code="internal", message="fixture render failed")))
                        continue
                    raster = Image.new("RGBA", (width, height), color)
                    ImageDraw.Draw(raster).rectangle((0, 0, width - 1, math.ceil(26 * scale) - 1),
                                                     fill=(255, 255, 0))
                    png = BytesIO()
                    raster.save(png, format="PNG")
                    send(dict(id=req["id"], ok=True, result=dict(
                        format="png", width=width, height=height, scale=scale,
                        canvasRect=dict(zip("xywh", (x, y, w, h))),
                        objects=[dict(id=target, type=kind, state="rendered",
                                      pixelRect=dict(zip("xywh", (0, 0, width, height))))],
                        data=base64.b64encode(png.getvalue()).decode("ascii"))))
            except (AssertionError, KeyError, OSError, ValueError) as error:
                if not stop.is_set():
                    failures.append(error)

        client.settimeout(4)
        client.connect(str(endpoint))
        send(dict(id="attach", method="client.attach", params=dict(
            version=json.loads(schema)["version"], schema=hashlib.sha256(schema).hexdigest()[:16],
            host="snapshot-fixture", identity="mch_X11Snapshots", boards=[board], serves=["view.render"])))
        reply = json.loads(wire.readline())
        require(reply.get("id") == "attach" and reply.get("ok") is True, f"snapshot drawer attach: {reply}")
        client.settimeout(None)
        worker = threading.Thread(target=serve)
        with interrupts:
            worker.start()
        try:
            yield
        finally:
            with interrupts:
                stop.set()
                hold.set()
                client.shutdown(socket.SHUT_RDWR)
                worker.join()
        require(not failures, f"snapshot renderer failed: {failures}")


def prove_html_video(box, viewer, easld, receipt, save):
    root = box.scratch / "snapshots"
    root.mkdir()
    html, video, fallback = "obj_html", "obj_video", "obj_fallback"
    tiles = {html: ("html", (80, 100, 300, 180)), video: ("video", (500, 100, 300, 180)),
             fallback: ("video", (80, 345, 300, 90))}
    cards = [card(id, kind, rect, index + 2, 1, title=title, **props)
             for index, (id, (kind, rect), title, props) in enumerate(zip(
                 tiles, tiles.values(), ("HTML fixture", "Video fixture", "Static fallback"),
                 (dict(html="<p>Snapshot fixture</p>"), dict(path="clip.mp4"), dict(path="missing.mp4"))))]
    cards += [card("obj_fit_start", "note", (0, 0, 32, 40), 1, 1),
              card("obj_fit_end", "note", (848, 440, 32, 40), 1, 1)]
    board = seed(box.home, root, cards)
    box.identities[board] = "<snapshot-board>"
    endpoint, proxy = box.scratch / "snapshots.sock", box.scratch / "snapshot-proxy.sock"
    trace, seen = [], []
    detail = receipt["html_video"]
    hold = threading.Event()
    hold.set()
    first = {html: (215, 53, 42), video: (23, 145, 215)}
    second = {html: (16, 170, 83), video: (138, 64, 216)}
    colors = {**first, fallback: None}

    def traffic():
        return [req["params"]["target"] for req in trace if req["method"] == "view.render"]

    with ExitStack() as stack:
        stack.enter_context(box.daemon("snapshot-easld", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "snapshot board did not open")
        display, env = software_display(box, stack)
        _, total = stack.enter_context(changes_proxy(proxy, endpoint, trace=trace))
        started = time.monotonic()
        proc, _ = stack.enter_context(box.child("snapshot-viewer", viewer, "--socket", proxy,
                                                "--board", board, "--no-recent", env=env))
        window = Window(box, display, proc)
        delta = (window.width // 2 - 440, window.canvas_height // 2 - 240)
        rects = {id: translated(rect, delta) for id, (_, rect) in tiles.items()}

        def pixels(image, expected):
            samples = {}
            for id, color in expected.items():
                x, y, w, h = rects[id]
                sample = image.getpixel((x + w // 2, y + (h + 26) // 2))
                require(sample == color, f"{id}: snapshot body is {sample}, want {color}")
                require(match(image.getpixel((x + w - 7, y + 18)), "header"), f"{id}: host title painted in body")
                samples[id] = sample
            return dict(body_samples=samples)

        def look(label, expected):
            frame(window, receipt, label, lambda image: pixels(image, expected), started)
            save()

        flat = COLORS["body"]
        look("01-no-renderer", dict.fromkeys(tiles, flat))
        until("initial renderer probe", proc, lambda: require(len(traffic()) == 1, f"render traffic: {traffic()}"))
        detail["no_renderer_idle"] = browser_idle(window, total)

        away = rpc(endpoint, "object.create", board=board, type="html",
                   props=dict(title="Offscreen HTML", html="<p>Offscreen</p>"), overlap="allow",
                   frame=dict(x=80, y=1800, w=300, h=180))["object"]["id"]
        with snapshot_drawer(endpoint, board, tiles, colors, hold, seen):
            look("02-first-snapshots", {**first, fallback: flat})
            colors.update(second)
            look("03-refreshed-snapshots", {**second, fallback: flat})
            with terminal_damage(window) as damage:
                damage()
                before = len(traffic())
                time.sleep(1.1)
                detail["unchanged"] = dict(redraws=damage(), render_reads=len(traffic()) - before)
            require(detail["unchanged"]["redraws"] == 0 and detail["unchanged"]["render_reads"] >= 1,
                    f"unchanged frames redrew or stopped sampling: {detail['unchanged']}")
            colors[html] = None
            until("transient HTML render failure", proc, lambda: require(
                any(row["target"] == html and row["color"] is None for row in seen), "no failed HTML request"))
            look("04-last-good-snapshot", {**second, fallback: flat})

            hold.clear()
            first_held = len(seen)
            until("renderer held", proc, lambda: require(len(seen) > first_held, "no pending delegated render"))
            held_count = len(traffic())
            x, y, w, h = rects[html]
            move = ("mousemove", "--window", window.id)
            crop = (x - 4, y - 4, x + w + 4, y + h + 4)
            window.xdo(*move, x + w // 2, y + 13)

            def selected(image):
                outline = canvas_outline(image, *image.size)
                require(outline and outline[2] - outline[0] >= w - 4
                        and outline[3] - outline[1] >= h - 4, f"missing full selection ring: {outline}")

            browser_response(window, detail, "select-during-render", crop,
                             lambda: window.xdo("click", "--delay", 0, 1), selected)
            host = object_on(endpoint, board, html)
            # Start away from the selection click so the second press is not a double click.
            window.xdo(*move, x + w // 2 - 50, y + 13, "mousedown", 1,
                       *move, x + w // 2 - 20, y + 13, "mouseup", 1)

            def moved_tile():
                moved = object_on(endpoint, board, html)
                target = tuple(moved["frame"][key] for key in "xywh")
                dx = target[0] - host["frame"]["x"]
                require(moved["rev"] > host["rev"] and 24 <= dx <= 36,
                        f"tile did not move by the drag (with grid snapping): {moved['frame']}")
                return target

            target = until("HTML tile moved while a snapshot is pending", proc, moved_tile)
            x, y, w, h = map(round, translated(target, delta))
            tiles[html] = ("html", target)
            colors[html] = second[html]
            detail["moved_frame"] = target
            browser_response(window, detail, "scroll-during-render", (x + 12, y + h - 9, x + 16, y + h - 4),
                             lambda: window.xdo(*move, x + 14, y + 100, "click", "--delay", 0, 5),
                             lambda image: require(match(image.getpixel((2, 2)), "background"),
                                                   "wheel did not pan the canvas over HTML"))
            time.sleep(.55)
            require(len(traffic()) == held_count, "a render was dispatched while the first was still delegated")
            window.drag((940, 500), (940, 1))
            quiet(proc)
            hold.set()
            detail["hidden_idle"] = browser_idle(window, total)
            require(len(traffic()) == held_count and away not in traffic(), "a hidden tile requested a render")
            detail["smallest_render_interval_ms"] = round(min(
                b["at"] - a["at"] for a, b in zip(seen, seen[1:])) * 1000, 2)
            require(detail["smallest_render_interval_ms"] >= 470, "render dispatch exceeded its cadence")
            detail["render_requests"] = len(seen)
            detail["idle_cpu_delta_ms"] = round(
                detail["hidden_idle"]["cpu_ms"] - detail["no_renderer_idle"]["cpu_ms"], 3)
            baseline, hidden = detail["no_renderer_idle"], detail["hidden_idle"]
            require(hidden["cpu_ms"] <= baseline["cpu_ms"] + 1 and hidden["slices"] <= baseline["slices"] + 4,
                    f"hidden snapshots increased idle CPU or scheduling slices: {baseline} → {hidden}")
            window.quit()


BROWSER_FRAME = (72, 100, 480, 260)
BROWSER_OFFSCREEN = (72, 760, 480, 260)
BROWSER_SIZE = (320, 80)
BROWSER_TOOLBAR = 28
BROWSER_SWATCHES = ((230, 52, 39), (20, 187, 80), (44, 99, 230), (226, 165, 28))
BROWSER_DRAWER = dict(id="mch_X11Proof", host="x11-proof")


def browser_swatches(seq):
    step = (seq - 1) % len(BROWSER_SWATCHES)
    return BROWSER_SWATCHES[step:] + BROWSER_SWATCHES[:step]


def browser_png(seq):
    w, h = BROWSER_SIZE
    image = Image.new("RGB", BROWSER_SIZE)
    for i, rgb in enumerate(browser_swatches(seq)):
        x, y = (i % 2) * (w // 2), (i // 2) * (h // 2)
        image.paste(rgb, (x, y, x + w // 2, y + h // 2))
    encoded = BytesIO()
    image.save(encoded, format="PNG")
    return base64.b64encode(encoded.getvalue()).decode("ascii")


@contextmanager
def browser_drawer(endpoint, board, ids, *, handoff_tile=None):
    schema = (Path(__file__).resolve().parents[3] / "schema/easl-api.json").read_bytes()
    size = dict(zip("wh", BROWSER_SIZE))
    pngs = [browser_png(seq) for seq in range(1, 6)]
    streams, trace, failures, answers = {}, [], [], {}
    stopping, write_lock = threading.Event(), threading.Lock()
    with socket.socket(socket.AF_UNIX) as client, client.makefile("rb") as wire:
        def send(message):
            with write_lock:
                client.sendall(json.dumps(message).encode() + b"\n")

        def push(event, stream, **data):
            send(dict(event=event, board=board, data=dict(stream=stream, **data)))

        def dialog(stream, id, kind, answer, *, origin="https://example.test", message, **data):
            if answer is not None:
                answers[stream, id] = dict(stream=stream, dialog=id, **answer)
            push("surface.dialog", stream, dialog=id, kind=kind, origin=origin, message=message, **data)

        def draw(stream, state):
            require(state.sent < len(pngs), f"{stream}: more scroll frames than expected")
            data = pngs[state.sent]
            state.sent += 1
            push("surface.frame", stream, seq=state.sent, input=state.input, size=size, scale=1,
                 format="png", data=data, width=size["w"], height=size["h"], back=False,
                 forward=False, loading=False)

        def serve():
            try:
                for line in wire:
                    req = json.loads(line)
                    method, params = req["method"], req["params"]
                    result, repaint, unhandled = {}, False, None
                    if method == "surface.stream":
                        require(params["id"] in ids, f"unexpected tile stream: {params}")
                        require(0 < params.get("scale", 1) <= 2, f"unbounded stream scale: {params}")
                        events = set(req["surfaceEvents"])
                        require({"surface.frame", "surface.dialog", "surface.scrollUnhandled"} <= events,
                                f"missing private browser subscriptions: {req}")
                        stream = f"str_{len(streams) + 1}"
                        state = streams[stream] = SimpleNamespace(
                            sent=0, ack=-1, input=0, scrolls=0, wheels=0, first_gesture=None,
                            handoff=params["id"] == handoff_tile, stopped=False)
                        result = dict(stream=stream, size=size, scale=1)
                        if handoff_tile is not None:
                            result["scrollGestures"] = True
                    else:
                        stream = params["stream"]
                        state = streams[stream]
                        require(not state.stopped, f"request after stop: {req}")
                        if method == "surface.ack":
                            ack = params["frame"]
                            require(ack == state.sent == state.ack + 1, f"{stream}: unexpected frame credit {ack}")
                            state.ack = ack
                            repaint = ack == 0 or state.scrolls > 0
                        elif method == "surface.input":
                            for event in params["events"]:
                                seq = event["seq"]
                                require(isinstance(seq, int) and seq > state.input, f"out of order input: {event}")
                                state.input = seq
                                if event["kind"] != "scroll":
                                    continue
                                state.wheels += 1
                                if state.handoff:
                                    if state.wheels == 1:
                                        state.first_gesture = event["gesture"]
                                    elif state.wheels == 3:
                                        unhandled = state.first_gesture
                                    elif state.wheels == 4:
                                        unhandled = (1 << 53) - 1
                                    elif state.wheels == 5:
                                        unhandled = event["gesture"]
                                        continue
                                    elif state.wheels > 5:
                                        raise AssertionError(f"wheel burst leaked back to the page: {event}")
                                state.scrolls += 1
                            result = dict(accepted=len(params["events"]))
                            repaint = state.scrolls > 0 and state.ack == state.sent
                        elif method == "surface.answer":
                            answer = answers.pop((stream, params["dialog"]), None)
                            require(answer is not None and params == answer,
                                    f"unexpected dialog answer: got {params}, want {answer}")
                        elif method == "surface.stop":
                            state.stopped = True
                            result = dict(stopped=True)
                        else:
                            require(method == "surface.progress", f"unexpected drawer request: {req}")
                    trace.append((method, params, stream))
                    send(dict(id=req["id"], ok=True, result=result))
                    if unhandled is not None:
                        push("surface.scrollUnhandled", stream, gesture=unhandled)
                    if repaint:
                        if state.scrolls:
                            state.scrolls -= 1
                        draw(stream, state)
                require(stopping.is_set(), "easld disconnected the drawing client")
            except (AssertionError, KeyError, OSError, ValueError) as error:
                if not stopping.is_set():
                    failures.append(error)

        def seen(method, stream=None):
            if failures:
                raise RuntimeError(f"drawing client failed: {failures[0]}") from failures[0]
            return [(params, link) for kind, params, link in trace
                    if method == kind and stream in (None, link)]

        client.settimeout(4)
        client.connect(str(endpoint))
        send(dict(id="attach", method="client.attach", params=dict(
            version=json.loads(schema)["version"], schema=hashlib.sha256(schema).hexdigest()[:16],
            host=BROWSER_DRAWER["host"], identity=BROWSER_DRAWER["id"], boards=[board],
            serves=["browser.call", "surface.stream", "surface.ack", "surface.progress", "surface.input",
                    "surface.answer", "surface.stop"])))
        reply = json.loads(wire.readline())
        require(reply.get("id") == "attach" and reply.get("ok") is True, f"drawer attach failed: {reply}")
        client.settimeout(None)
        thread = threading.Thread(target=serve)
        with ExitStack() as stack:
            def close():
                with interrupts:
                    stopping.set()
                    client.shutdown(socket.SHUT_RDWR)
                    thread.join()

            with interrupts:
                thread.start()
                stack.callback(close)
            yield seen, dialog
        seen("surface.stop")


def browser_tile_pixels(image, rect, seq, around=4):
    """The board is `around` px from the tile: a mark's ring is nearer."""
    x, y, w, h = rect
    center_x, center_y = x + w // 2, y + (TILE_HEADER + BROWSER_TOOLBAR + h) // 2
    samples = [image.getpixel((center_x + dx, center_y + dy)) for dy in (-23, 23) for dx in (-72, 72)]
    require(all(max(abs(a - b) for a, b in zip(got, want)) <= 4
                for got, want in zip(samples, browser_swatches(seq))),
            f"frame {seq} at {rect} has the wrong pixels: {samples}")
    for row in (y + TILE_HEADER + BROWSER_TOOLBAR + 12, y + h - 17):
        rgb = image.getpixel((center_x + 72, row))
        require(max(rgb) - min(rgb) <= 4, f"frame {seq} fills its letterbox at row {row}: {rgb}")
    require(match(image.getpixel((x + w - 20, y + 8)), "header") and
            match(image.getpixel((x + w - 20, y - around)), "background") and
            match(image.getpixel((x - around, y + 8)), "background") and
            match(image.getpixel((x + w + around - 1, y + 8)), "background"),
            f"frame {seq} moved the browser tile away from {rect}")
    return dict(seq=seq, rect=rect, png_pixels=samples)


def browser_idle(window, total_rpcs):
    quiet(window.process)
    with terminal_damage(window) as damage:
        damage()
        before = total_rpcs()
        rest = idle(window.process.pid, seconds=1)
        rest.update(redraws=damage(), rpcs=total_rpcs() - before)
    require(rest["redraws"] == rest["rpcs"] == 0, f"idle browser did work: {rest}")
    return rest


def browser_response(window, detail, label, crop, dispatch, check):
    with terminal_damage(window, crop=crop) as (damage, capture):
        damage()
        started = time.monotonic()
        dispatch()
        last = "no XDamage event"
        while True:
            events = damage()
            if events:
                detail["response_damage_events"] += events
                try:
                    check(capture())
                except AssertionError as error:
                    last = str(error)
                else:
                    response = time.monotonic() - started
                    detail["response_ms"][label] = round(response * 1000, 2)
                    if response < .05:
                        return
                    last = f"matching pixels took {response * 1000:.2f} ms"
            if time.monotonic() - started >= .05:
                detail["stalls_ge_50ms"] += 1
                raise AssertionError(f"{label}: no matching X11 frame before 50 ms: {last}")
            time.sleep(.002)


def browser_typing_shortcuts(window, typing):
    before = len(typing())
    # The board keeps Ctrl+T, W and N, as a browser does.
    chords = ("ctrl+f", "ctrl+z", "ctrl+y")
    # Page undo and redo are Command+Z and Command+Shift+Z even on Linux.
    keys = [(key, 1 << 18) for key in "f"] + [("z", 1 << 20), ("z", (1 << 20) | (1 << 17))]
    expected = [(key, mods, action) for key, mods in keys for action in ("down", "up")]
    window.xdo("key", *chords)

    def delivered():
        received = [(e.get("plain"), e.get("mods"), e.get("action")) for e in typing()[before:]]
        require(received == expected, f"typing page lost or changed shortcuts: {received}")
        return received

    return until("canvas chords delivered to the typing page", window.process, delivered)


def prove_browser_tiles(box, viewer, easld, receipt, save):
    endpoint = box.scratch / "browser-host.sock"

    def open_board(name):
        root = box.scratch / name
        root.mkdir()
        board = rpc(endpoint, "board.open", root=str(root))["board"]
        box.identities[board] = f"<{name}-board>"
        return board

    def create(board, kind, rect, **props):
        props, scope = setup_scope(kind, props)
        return rpc(endpoint, "object.create", board=board, type=kind, frame=dict(zip("xywh", rect)),
                   overlap="allow", props=props, **scope)["object"]["id"]

    def anchors(board):
        create(board, "note", (0, 0, 32, 40))
        create(board, "note", (848, 440, 32, 40))

    def browser(board, rect, title):
        return create(board, "browser", rect, title=title, url="https://example.test/private-browser-proof",
                      drawingMachine=BROWSER_DRAWER)

    with ExitStack() as stack:
        stack.enter_context(box.daemon("browser-easld", easld, endpoint))
        display, env = software_display(box, stack)
        for mode in ("socket", "relay"):
            board, fallback = open_board(f"browser-{mode}"), open_board(f"fallback-{mode}")
            anchors(board)
            anchors(fallback)
            ids = {"main": browser(board, BROWSER_FRAME, "Live browser")}
            unavailable = browser(fallback, BROWSER_FRAME, "Browser without a drawer")
            proxy = box.scratch / f"browser-{mode}.sock"
            access = (("--socket", proxy) if mode == "socket" else
                      ("--relay", shlex.join(("nc", "-U", "-N", str(proxy)))))
            trace = []
            detail = receipt["browser_tiles"][mode] = dict(
                stalls_ge_50ms=0, response_ms={}, response_damage_events=0)
            started = time.monotonic()
            with browser_drawer(endpoint, board, ids.values(), handoff_tile=ids["main"]) as (seen, dialog), \
                    changes_proxy(proxy, endpoint, trace=trace) as (_, total_rpcs), \
                    box.child(f"browser-{mode}", viewer, *access, "--board", board, "--no-recent", env=env) as (proc, _):
                window = Window(box, display, proc)
                dx, dy = window.width // 2 - 440, window.canvas_height // 2 - 240
                x, y, w, h = rect = translated(BROWSER_FRAME, (dx, dy))
                inside, outside = (x + w // 2, y + 130), (x + w + 25, y + 130)
                move = ("mousemove", "--window", window.id)
                began = {}
                dialog_area = (window.width // 2 - 170, 56, window.width // 2 + 170, 150)

                def traffic(method):
                    return [req["params"] for req in trace if req["method"] == method]

                def look(label, area, seq):
                    frame(window, receipt, f"browser-{mode}-{label}",
                          lambda image: browser_tile_pixels(image, area, seq), started)

                def dialog_pixels(image, visible):
                    ink = bright_pixels(image, dialog_area)
                    require((ink >= 40) == visible, f"expected dialog visible={visible}, got {ink} bright pixels")
                    return dict(dialog_ink=ink)

                def show_dialog(stream, label, kind, answer, **fields):
                    browser_response(window, detail, label, dialog_area,
                                     lambda: dialog(stream, label, kind, answer, **fields),
                                     lambda image: require(bright_pixels(image, (0, 0, image.width, image.height)) >= 40,
                                                           "no page dialog text"))
                    frame(window, receipt, f"browser-{mode}-{label}",
                          lambda image: dialog_pixels(image, True), time.monotonic())

                def dialog_gone():
                    until("dismissed browser dialog", proc, lambda: dialog_pixels(window.capture(), False))

                def open_stream(tile):
                    def opened():
                        matches = [stream for params, stream in seen("surface.stream") if params["id"] == ids[tile]]
                        require(len(matches) == 1, f"{tile} streams: {matches}")
                        return matches[0]

                    began[tile] = until(f"open {tile} stream", proc, opened)
                    return began[tile]

                def ack(stream, last):
                    def credited():
                        frames = [params["frame"] for params, _ in seen("surface.ack", stream)]
                        require(frames == list(range(last + 1)), f"{stream} frame credits: {frames}")
                        return frames

                    return until(f"ack through {last}", proc, credited, interval=.002)

                def stopped(tile):
                    stream = began[tile]
                    request = {"stream": stream}
                    until(f"stop {tile} stream", proc, lambda: require(
                        traffic("surface.stop").count(request) == 1 and
                        seen("surface.stop", stream) == [(request, stream)],
                        f"no single explicit viewer stop for {tile}: {traffic('surface.stop')}"))

                main = open_stream("main")
                look("initial", rect, 1)
                detail["initial_acks"] = ack(main, 1)
                require(BROWSER_OFFSCREEN[1] + dy >= window.canvas_height, "the offscreen fixture is visible")
                ids["offscreen"] = browser(board, BROWSER_OFFSCREEN, "Offscreen browser")
                quiet(proc)
                require([params["id"] for params in traffic("surface.stream")] == [ids["main"]],
                        "a stream was opened for the offscreen browser")
                detail["offscreen_streams_before_pan"] = 0

                def inputs():
                    return [event for params, _ in seen("surface.input", main) for event in params["events"]]

                def typing():
                    return [event for event in inputs() if event["kind"] in ("text", "key", "compose", "unmark")]

                window.xdo(*move, *inside, "key", "x")
                quiet(proc)
                require(not typing(), f"unselected browser received typing: {typing()}")

                window.xdo("click", "--delay", 0, 1, "key", "y")

                def typed():
                    events = typing()
                    chars = [event.get("text") or event.get("chars") or event.get("plain")
                             for event in events if event["kind"] == "text" or
                             event["kind"] == "key" and event["action"] == "down"]
                    require(chars and all(char == "y" for char in chars),
                            f"selected browser did not receive only y: {events}")
                    return events

                until("selected browser typing", proc, typed)
                quiet(proc)
                detail["typing"] = typed()
                detail["typing_shortcuts"] = browser_typing_shortcuts(window, typing)
                drag_end = (inside[0] + 72, inside[1] + 36)
                window.xdo("mousedown", 1, *move, *drag_end, "mouseup", 1)

                def pointer():
                    events = [event for event in inputs() if event["kind"] == "mouse" and event["action"] != "move"]
                    actions = [event["action"] for event in events]
                    require(actions[:3] == ["down", "up", "down"] and actions[-1] == "up" and
                            actions[3:-1] and set(actions[3:-1]) == {"drag"},
                            f"click and drag were not delivered in order: {events}")
                    require(events[0]["x"] == events[1]["x"] == events[2]["x"] and
                            events[0]["y"] == events[1]["y"] == events[2]["y"] and
                            abs(events[0]["x"] - BROWSER_SIZE[0] / 2) < 3 and
                            all(0 <= event["x"] < BROWSER_SIZE[0] and 0 <= event["y"] < BROWSER_SIZE[1]
                                for event in events) and
                            events[-2]["x"] > events[2]["x"] and events[-2]["y"] > events[2]["y"],
                            f"drag did not travel across browser coordinates: {events}")
                    return events

                detail["pointer"] = until("browser click and drag", proc, pointer)
                time.sleep(SETTLE_S)
                crop = (x - 4, y - 4, x + w + 4, y + h)
                window.xdo(*move, *inside)

                def wheel(button):
                    window.xdo("click", "--delay", 0, button)

                for seq, (label, button) in enumerate((
                        ("vertical", 5), ("vertical-outside-same-gesture", 5),
                        ("horizontal", 7), ("horizontal-back", 6)), 2):
                    if seq == 3:
                        window.xdo(*move, *outside)
                    elif seq == 4:
                        time.sleep(SETTLE_S)
                        window.xdo(*move, *inside)
                    try:
                        browser_response(window, detail, label, crop, lambda: wheel(button),
                                         lambda image: browser_tile_pixels(image, (4, 4, w, h), seq))
                        detail["latest_acks"] = ack(main, seq)
                    except AssertionError:
                        detail["wheel"] = [event for event in inputs() if event["kind"] == "scroll"]
                        raise

                wheels = [event for event in inputs() if event["kind"] == "scroll"]
                require([(bool(event["dx"]), bool(event["dy"])) for event in wheels] ==
                        [(False, True), (False, True), (True, False), (True, False)],
                        f"wheel axes or gesture target changed: {wheels}")
                require(wheels[0]["dy"] * wheels[1]["dy"] > 0 and wheels[2]["dx"] * wheels[3]["dx"] < 0,
                        f"wrong wheel directions: {wheels}")
                gestures = [event.get("gesture") for event in wheels]
                require(all(type(g) is int and g > 0 for g in gestures) and
                        gestures[0] == gestures[1] != gestures[2] == gestures[3],
                        f"wrong gesture identities across wheel bursts: {wheels}")
                detail["wheel"] = wheels
                started = time.monotonic()
                look("wheeled", rect, 5)
                detail["idle"] = browser_idle(window, total_rpcs)

                pan = round(wheels[2]["dx"] * 16)
                left = min(x, x + pan) - 4
                handoff_crop = (left, y - 4, max(x, x + pan) + w + 4, y + h)
                browser_response(window, detail, "board-handoff", handoff_crop, lambda: wheel(7),
                                 lambda image: browser_tile_pixels(image, (x + pan - left, 4, w, h), 5))
                browser_response(window, detail, "handoff-next-wheel", handoff_crop, lambda: wheel(6),
                                 lambda image: browser_tile_pixels(image, (x - left, 4, w, h), 5))
                quiet(proc)
                after_handoff = [event for event in inputs() if event["kind"] == "scroll"]
                require(len(after_handoff) == 5 and type(after_handoff[-1].get("gesture")) is int and
                        after_handoff[-1]["gesture"] not in gestures,
                        f"the page should receive only the first notch of the new burst: {after_handoff}")
                detail["handoff"] = dict(event=after_handoff[-1], board_pan_px=pan, reverse_stayed_on_board=True)

                # The save selects the note. A single return click must deliver the next key.
                click = ("click", "--delay", 0, 1)
                window.xdo(*move, *inside, *click)
                before_note, before_input = len(typing()), len(inputs())
                window.xdo(*move, 78, window.height - 10, *click)
                quiet(proc)
                window.xdo(*move, 100, window.canvas_height - 64, *click)
                until("New Note blurs the page", proc, lambda: require(
                    any(event["kind"] == "focus" and not event["on"] for event in inputs()[before_input:]),
                    "page still focused"))
                window.xdo("type", "--delay", 0, "Back to the page")
                window.xdo("key", "--delay", 0, "ctrl+Return")

                def saved_note():
                    notes = [obj["id"] for obj in rpc(endpoint, "board.get", board=board)["objects"]
                             if obj["type"] == "note" and obj["props"].get("title") == "Back to the page"]
                    require(len(notes) == 1, f"expected one saved note: {notes}")
                    return notes[0]

                note = until("New Note saved", proc, saved_note)
                dialog_gone()
                window.xdo(*move, x + 55, inside[1], *click, "key", "--delay", 0, "a")

                def first_key():
                    events = [(event.get("action"), event.get("chars")) for event in typing()[before_note:]]
                    require(events == [("down", "a"), ("up", "a")], f"wrong page keys after return click: {events}")
                    return events

                detail["new_note_first_page_key"] = until("first key after return to page", proc, first_key)
                rpc(endpoint, "object.delete", board=board, id=note)
                look("after-note-return", rect, 5)
                window.xdo(*move, *inside)
                before_dialogs = typing()

                expected_answers = []
                for label, kind, answer, keys, fields in (
                        ("alert-escape", "alert", dict(accept=True), ("Escape",), dict(origin="")),
                        ("confirm-ok", "confirm", dict(accept=True), ("Return",), {}),
                        ("confirm-cancel", "confirm", dict(accept=False), ("Escape",), {}),
                        ("prompt-caret", "prompt", dict(accept=True, text="abc"),
                         ("Home", "Right", "b", "Return"), dict(text="ac")),
                        ("prompt-select-all", "prompt", dict(accept=True, text="new"),
                         ("ctrl+a", "n", "e", "w", "Return"), dict(text="old")),
                        ("prompt-cancel", "prompt", dict(accept=False), ("End", "x", "Escape"), dict(text="seed"))):
                    show_dialog(main, label, kind, answer, message="JavaScript dialog from the private page.", **fields)
                    window.xdo("key", *keys)
                    expected_answers.append(dict(stream=main, dialog=label, **answer))
                    until(f"exact dialog answer for {label}", proc, lambda: require(
                        [params for params, _ in seen("surface.answer", main)] == expected_answers and
                        traffic("surface.answer") == expected_answers,
                        f"wrong viewer answers: {traffic('surface.answer')}"), interval=.01)
                    dialog_gone()
                quiet(proc)
                require(typing() == before_dialogs, f"dialog keys leaked to the browser: {typing()}")
                detail["dialog_answers"] = traffic("surface.answer")

                before = len(inputs())
                started = time.monotonic()
                shift = 80
                window.drag(inside, (inside[0] + shift, inside[1]))
                look("space-pans", translated(rect, (shift, 0)), 5)
                quiet(proc)
                leaked = [event for event in inputs()[before:] if event["kind"] in ("key", "text", "scroll") or
                          event["kind"] == "mouse" and event["action"] != "move"]
                require(not leaked, f"Space-drag leaked into the browser: {leaked}")
                window.xdo("key", "ctrl+shift+Escape", *move, window.width - 20, 130, "click", 1, "key", "z")
                quiet(proc)
                require(typing() == before_dialogs, f"typing after deselection leaked: {typing()}")

                started = time.monotonic()
                travel = 540
                window.drag((window.width - 20, 580), (window.width - 20, 580 - travel))
                other = open_stream("offscreen")
                look("panned-in", translated(BROWSER_OFFSCREEN, (dx + shift, dy - travel)), 1)
                detail["panned_in_acks"] = ack(other, 1)
                stopped("main")
                detail["offscreen_stop"] = True

                window.xdo("key", "b")

                def switcher(rows):
                    state = switcher_state(window, window.capture())
                    require(state is not None and len(state["rows"]) == rows, f"expected {rows} boards: {state}")

                until("board switcher", proc, lambda: switcher(2))
                window.xdo("type", "--delay", 12, f"fallback-{mode}")
                until("filtered board switcher", proc, lambda: switcher(1))
                started = time.monotonic()
                window.xdo("key", "Return")

                def fallback_pixels(image):
                    bar = y + TILE_HEADER + 1
                    metadata = bright_pixels(image, (x + 84, bar, x + w - 8, bar + BROWSER_TOOLBAR))
                    below = bright_pixels(image, (x + 6, bar + BROWSER_TOOLBAR, x + w - 8, y + h - 5))
                    require(metadata >= 35 and not below and match(image.getpixel((x + w - 12, y + 115)), "body"),
                            f"no static browser URL preview: {metadata} metadata pixels, {below} below")
                    return dict(metadata_ink=metadata, unexpected_ink=below)

                frame(window, receipt, f"browser-{mode}-no-drawer-fallback", fallback_pixels, started)
                stopped("offscreen")
                detail["board_switch_stop"] = True
                detail["fallback_idle"] = browser_idle(window, total_rpcs)
                opens = [params["id"] for params in traffic("surface.stream")]
                require(opens in ([ids["main"], ids["offscreen"]], [ids["main"], ids["offscreen"], unavailable]),
                        f"unexpected stream attempts or fallback retries: {opens}")
                detail["fallback_stream_attempts"] = opens.count(unavailable)
                require(not traffic("surface.progress"), "direct PNG frames unexpectedly used chunk receipts")
                window.xdo("key", "r")
                until("explicit browser retry", proc, lambda: require(
                    sum(params["id"] == unavailable for params in traffic("surface.stream")) ==
                    detail["fallback_stream_attempts"] + 1, "R did not retry the fallback"))
                detail["retry_idle"] = browser_idle(window, total_rpcs)
                window.xdo("key", "equal")
                quiet(proc)
                fallback_pixels(window.capture())
                zoom_toggle = (*move, window.width - 44, window.canvas_height + 12, "click", 1)
                window.xdo(*zoom_toggle, "key", "equal")
                zx = round(window.width / 2 + (x - window.width / 2) * 1.25)
                zy = round(window.canvas_height / 2 + (y - window.canvas_height / 2) * 1.25)
                until("zoom above 100%", proc, lambda: require(
                    match(window.capture().getpixel((zx + 20, zy + 4)), "header"),
                    "the footer toggle did not let the zoom key enlarge the board"))
                window.xdo(*move, window.width - 28, window.canvas_height + 12, "click", 1)
                until("centered clamp at 100%", proc, lambda: fallback_pixels(window.capture()))
                detail["zoom_toggle_clamps"] = True
                detail["zoom_idle"] = browser_idle(window, total_rpcs)

                ids["fallback"] = unavailable
                with browser_drawer(endpoint, fallback, ids.values()) as (seen, dialog):
                    started = time.monotonic()
                    restored = open_stream("fallback")
                    look("drawer-attached", rect, 1)
                    detail["availability_acks"] = ack(restored, 1)
                    window.xdo(*move, *inside)
                    browser_response(window, detail, "legacy-page-wheel", crop, lambda: wheel(5),
                                     lambda image: browser_tile_pixels(image, (4, 4, w, h), 2))
                    detail["legacy_wheel_acks"] = ack(restored, 2)
                    legacy = [event for params, _ in seen("surface.input", restored)
                              for event in params["events"] if event["kind"] == "scroll"]
                    require(len(legacy) == 1 and "gesture" not in legacy[0], f"legacy page wheel: {legacy}")
                    quiet(proc)
                    browser_tile_pixels(window.capture(), rect, 2)

                    show_dialog(restored, "dialog-before-stop", "prompt", None,
                                message="This prompt must close when its stream stops.", text="unanswered")
                    rpc(endpoint, "object.update", board=fallback, id=unavailable, frame=dict(h=40))
                    until("stop browser below body threshold", proc, lambda: require(
                        seen("surface.stop", restored) == [({"stream": restored}, restored)],
                        "browser still streaming below the body threshold"))
                    dialog_gone()
                    detail["shrink_stop"] = True
                    detail["shrunken_idle"] = browser_idle(window, total_rpcs)
                    require(traffic("surface.answer") == expected_answers, "stream stop answered a pending dialog")
                    detail["dialog_stop_cleanup"] = True

                    rpc(endpoint, "object.update", board=fallback, id=unavailable, frame=dict(h=h))
                    def reopened():
                        streams = [stream for params, stream in seen("surface.stream") if params["id"] == unavailable]
                        require(len(streams) == 2, f"expected a new stream after making the body visible: {streams}")
                        return streams[-1]

                    grown = until("stream after restore", proc, reopened)
                    detail["restored_acks"] = ack(grown, 1)
                    rpc(endpoint, "object.delete", board=fallback, id=unavailable)
                    until("stop deleted browser", proc, lambda: require(
                        seen("surface.stop", grown) == [({"stream": grown}, grown)],
                        "deleted browser was not stopped"))
                    detail["delete_stop"] = True

                    ids["closing"] = browser(fallback, BROWSER_FRAME, "Browser at viewer exit")
                    closing = open_stream("closing")
                    detail["closing_acks"] = ack(closing, 1)
                    detail["peak_rss_kib"] = peak_rss_kib(proc.pid)
                    window.quit()
                    require(seen("surface.stop", closing) == [({"stream": closing}, closing)]
                            and {"stream": closing} in traffic("surface.stop"), "viewer exit did not stop browser")
                    detail["viewer_close_stop"] = True
            save()
            rpc(endpoint, "board.close", board=fallback)
            rpc(endpoint, "board.close", board=board)


def prompt_dock_top(image, canvas_height, canvas_width=None):
    left = dock_span(canvas_width or image.width)[0]
    # Past the corners, in the padding above and below what the dock holds.
    x = left + FLOAT_RADIUS + 4
    bottom = canvas_height - DOCK_INSET
    pixels = image.load()
    require(match(pixels[x, bottom - 1], "edge") and match(pixels[x, bottom - 2], "floating"),
            "no Prompt dock at the canvas bottom")
    # The padding at the left runs from corner to corner.
    end = next((y for y in range(bottom - 5, -1, -1) if not match(pixels[left + 6, y], "floating")), 0)
    top = next((y for y in range(end + 1, max(end - 4, -1), -1) if match(pixels[x, y], "edge")), None)
    require(top is not None and match(pixels[x, top + 1], "floating"), "no top edge of Prompt dock")
    return top


def walkthrough_stop_pixels(image, rect, dock_top, color="selected"):
    x, y, w, h = rect
    left, top, right, bottom = map(round, (x, y, x + w, y + h))
    require(0 <= left < right <= image.width and 0 <= top < bottom <= dock_top,
            f"stop {rect} does not fit above the Prompt dock at y={dock_top}")
    pixels = image.load()
    span = right - left
    for row in (top, bottom - 1):
        for px in (left + span // 4, right - span // 4):
            require(any(shaded(pixels[px, py], color)
                        for py in range(max(0, row - 2), min(row + 3, dock_top))),
                    f"missing {color} stop edge at {(px, row)} above Prompt dock y={dock_top}")
    mid = top + (bottom - top) * 2 // 5
    for edge in (left, right - 1):
        require(any(match(pixels[px, mid], color)
                    for px in range(max(0, edge - 2), min(edge + 3, image.width))),
                f"missing {color} stop edge at {(edge, mid)}")
    header = "reveal_header" if color == "reveal" else "header"
    require(match(pixels[right - 8, top + 10], header)
            and bright_pixels(image, (left + 8, top + 4, min(left + 88, right - 8), top + 20)) >= 3,
            f"no stop title at {rect}")
    return dict(dock_top=dock_top, stop_rect=rect)


def prove_walkthrough(box, viewer, easld, receipt, save):
    entry, last, below, diagonal, across = "entry", "last", "below", "diagonal", "across"
    rects = {
        entry: (0, 0, 480, 260),
        last: (-790, 20, 164, 128),
        below: (140, 440, 160, 100),
        diagonal: (484, 278, 72, 144),
        across: (720, 385, 360, 145),
        "other_entry": (920, -60, 90, 76),
        "other_last": (1012, 90, 68, 76),
    }

    def tile_id(tile):
        return "obj_Walk" + tile.replace("_", "")

    cards = [card(tile_id(entry), "browser", rects[entry], 1, 1, title="Walkthrough entry",
                  url="https://example.test/walkthrough", drawingMachine=BROWSER_DRAWER)]
    cards += [card(tile_id(tile), "note", rect, 2, 1, title=tile.replace("_", " ").title(), markdown="")
              for tile, rect in rects.items() if tile != entry]
    cards += [
        card("obj_walk_authored", "arrow", (-626, 84, 626, 46), 3, 1,
             **{"from": dict(object=tile_id(entry)), "to": dict(object=tile_id(last))},
             relation="next_step", label="Continue across the board"),
        card("obj_walk_caption", "arrow", (-708, 148, 928, 292), 4, 1,
             **{"from": dict(object=tile_id(last)), "to": dict(object=tile_id(below))}, label="next_step"),
        card("obj_walk_other", "arrow", (1010, -22, 2, 150), 5, 1,
             **{"from": dict(object=tile_id("other_entry")), "to": dict(object=tile_id("other_last"))},
             relation="next_step"),
    ]
    board = seed(box.home, box.cwd, cards)
    box.identities[board] = "<walkthrough-board>"
    endpoint = box.scratch / "walkthrough.sock"
    with ExitStack() as stack:
        stack.enter_context(box.daemon("walkthrough-easld", easld, endpoint))
        require(rpc(endpoint, "board.open", root=str(box.cwd))["board"] == board, "wrong walkthrough board")
        seen, _ = stack.enter_context(browser_drawer(endpoint, board, (tile_id(entry),)))
        display, env = software_display(box, stack)
        proc, log = stack.enter_context(box.child("walkthrough-viewer", viewer, "--socket", endpoint,
                                                  "--board", board, "--no-recent", env=env))
        window = Window(box, display, proc)
        move = ("mousemove", "--window", window.id)
        canvas = (0, 0, window.width, window.canvas_height)
        hint = (286, window.height - 20, 660, window.height)
        started = time.monotonic()

        def act(*args):
            nonlocal started
            started = time.monotonic()
            window.xdo(*args)

        def press(*keys):
            act("key", "--delay", 20, *keys)

        def centered(tile, dock_top):
            _, _, w, h = rects[tile]
            return (window.width - w) / 2, (dock_top - h) / 2, w, h

        def selection(image, rect):
            ring = canvas_outline(image, window.width, window.canvas_height)
            x, y, w, h = rect
            require(ring and all(abs(a - b) <= 3 for a, b in zip(ring, (x, y, x + w, y + h))),
                    f"selection ring {ring} does not match {rect}")
            return dict(ring=ring)

        def look(label, tile, *, rect=None, ready=False, notice_after=None, selected=True, typing=False):
            def check(image):
                require(not scrimmed(window, image), "a dialog covers the board")
                dock_top = prompt_dock_top(image, window.canvas_height) if selected else None
                expected = rect if rect is not None else centered(tile, dock_top)
                focused = False
                if typing is not False:
                    x, y, w, h = map(round, expected)
                    points = ((x + 1, y + h // 2), (x + w - 2, y + h // 2), (x + w // 2, y + 1))
                    focused = all(shaded(image.getpixel(p), "ring") for p in points)
                    require(typing is not True or focused, f"typing ring does not match {expected}")
                if focused:
                    observations = dict(typing_ring=expected)
                elif selected:
                    observations = selection(image, expected)
                else:
                    ring = canvas_outline(image, window.width, window.canvas_height)
                    require(ring is None, f"expected no selection, got {ring}")
                    observations = {}
                if selected:
                    observations.update(walkthrough_stop_pixels(image, expected, dock_top,
                                                               "ring" if focused else "selected"))
                if ready:
                    observations.update(browser_tile_pixels(image, tuple(map(round, expected)), 1))
                if notice_after:
                    require(not identical(image.crop(hint), notice_after.crop(hint)), "no sequence endpoint notice")
                return observations

            return frame(window, receipt, f"walkthrough-{label}", check, started)

        def page_keys():
            return {event.get("text") or event.get("chars") or event.get("plain")
                    for params, _ in seen("surface.input") for event in params["events"]
                    if event["kind"] == "text" or event["kind"] == "key" and event["action"] == "down"}

        def page_took(keys):
            until("browser typing", proc, lambda: require(page_keys() == keys, f"browser got {page_keys()}, want {keys}"))

        def history_kept_canvas_keys(label, *, rect=None):
            press("slash")
            until(label, proc, lambda: require(scrimmed(window, window.capture()), "the canvas did not open Find"))
            press("Escape")
            look(label, entry, rect=rect, ready=True)
            require(page_keys() == {"y", "u"}, f"history sent typing to the browser: {page_keys()}")

        def menu_items(image):
            rows = view_menu_rows(window, image)
            require(len(rows) >= 8, f"View is missing its history and Step rows: {rows}")
            return dict(step_rows=dict(zip(("Left", "Right", "Up", "Down"), rows[-6:-2])))

        until("walkthrough board load", proc,
              lambda: require("board.get loaded " in log.read_text(), "the board is still loading"))
        layout = PerfBoard(rpc(endpoint, "board.get", board=board)["objects"])
        overview = layout.opens(window)
        zoom, x, y = overview
        tile_x, tile_y, tile_w, tile_h = rects[entry]
        probe = (round(x + (tile_x + tile_w / 2) * zoom), round(y + (tile_y + tile_h / 2) * zoom))
        until("painted walkthrough board", proc, lambda: require(
            match(window.capture().getpixel(probe), "body"), "the entry card has not painted"))
        press("4")
        _, dx, dy = layout.after(window, overview, "4")
        initial = translated(rects[entry], (dx, dy))
        look("before-drag", entry, rect=initial, ready=True, selected=False)
        act(*move, 900, 310, "keydown", "space", "mousedown", 1, "key", "ctrl+alt+Right",
            *move, 755, 310)
        initial = translated(initial, (-145, 0))
        look("drag-blocks-step", entry, rect=initial, ready=True, selected=False)
        act("mouseup", 1, "keyup", "space")

        press("ctrl+alt+Right", "y")
        first = look("starts-at-entry", entry, rect=initial, ready=True, typing=True)
        page_took({"y"})
        press("ctrl+alt+Left", "u")
        first = look("stays-at-first-step", entry, rect=initial, notice_after=first, typing=True)
        page_took({"y", "u"})

        before_jump = first.crop(canvas)

        with terminal_damage(window, crop=(0, 0, window.width, window.height)) as (damage, capture):
            damage()
            act("key", "--delay", 0, "ctrl+alt+Right")

            def changed():
                require(damage(), "step did not paint")
                image = capture()
                require(not identical(image.crop(canvas), before_jump), "the camera has not moved")
                return image

            first_jump = until("first changed frame after the offscreen step", proc, changed, interval=.002)
            dock_top = prompt_dock_top(first_jump, window.canvas_height)
            stop = centered(last, dock_top)
            receipt["walkthrough"]["first_offscreen_frame"] = {
                **selection(first_jump, stop), **walkthrough_stop_pixels(first_jump, stop, dock_top),
            }
            first_jump.save(box.out / "walkthrough-first-offscreen-frame.png")
        end = look("authored-arrow-goes-left", last)
        press("ctrl+alt+Right")
        look("last-step-ignores-caption", last, notice_after=end)
        press("ctrl+alt+Left")
        look("reverse-authored-arrow", entry, typing=None)

        press("ctrl+bracketleft")
        look("back-to-last-step", last)
        press("ctrl+bracketleft")
        look("back-restores-entry-camera", entry, rect=initial, ready=True)
        history_kept_canvas_keys("back-restores-selection-without-typing", rect=initial)
        press("ctrl+bracketright")
        look("forward-to-last-step", last)
        press("ctrl+bracketright")
        look("forward-restores-centered-entry", entry, ready=True)
        history_kept_canvas_keys("forward-restores-selection-without-typing")
        receipt["walkthrough"]["browser_keys"] = sorted(page_keys())

        moves = (("Down", below), ("Right", across), ("Left", below), ("Up", entry))
        for direction, tile in moves:
            press(f"ctrl+alt+{direction}")
            look(f"key-{direction.lower()}-{tile}", tile, typing=None if tile == entry else False)
        for index, (direction, tile) in enumerate(moves):
            act(*move, 166, window.height - 10, "click", 1)
            if index == 0:
                name = "walkthrough-view-menu"
                frame(window, receipt, name, menu_items, started)
                menu = receipt["frames"][name]
            else:
                menu = until("View menu Step commands", proc, lambda: menu_items(window.capture()))
            act(*move, 185, menu["step_rows"][direction], "click", 1)
            look(f"menu-{direction.lower()}-{tile}", tile, typing=None if tile == entry else False)

        # Before the browser gets the mouse-up, the arrow still belongs to the page.
        entry_frame = look("ready-before-page-drag", entry, ready=True, typing=None)
        dock_top = prompt_dock_top(entry_frame, window.canvas_height)
        x, y, w, h = centered(entry, dock_top)
        act(*move, round(x + w / 2), round(y + h / 2), "mousedown", 1,
            "key", "--delay", 20, "ctrl+alt+Right")
        until("the drag owner got the step chord", proc, lambda: require("\uf703" in page_keys(),
              f"the browser did not get Right while dragging: {page_keys()}"))
        look("page-drag-keeps-step-chord", entry, ready=True, typing=True)
        act("mouseup", 1)
        receipt["walkthrough"]["browser_drag_keys"] = sorted(page_keys())

        act(*move, 925, 220, "click", 1)
        window.quit()
        save()


def prove_go_to(box, viewer, easld, receipt, save, *, zmx):
    detail = receipt["go_to"]
    bin_dir = box.home / ".local" / "bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    source = box.cwd / "numbered.py"
    source.write_text("".join(f"row_{n} = {n}\n" for n in range(1, 31)), encoding="utf-8")
    line = 19
    location = f"{source.name}:{line}"
    delayed_source = box.cwd / "delayed.txt"
    delayed_source.write_text("delayed:\n", encoding="utf-8")
    reuse_source = box.cwd / "justfile"
    reuse_source.write_text("default:\n", encoding="utf-8")
    input_log = box.scratch / "pty-input"
    input_log.touch()
    typed_lines = []

    with owned_terminal_board(box, easld, detail, save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        # Record empty lines too, so a Return leaking from the picker is visible in the real PTY.
        with (box.home / "terminal.rc").open("a", encoding="utf-8") as rc:
            rc.write('printf "%s\\n" "$PS1"\n'
                     f'while IFS= read -r line; do printf "%s\\n" "$line" >> {shlex.quote(str(input_log))}; done\n'
                     'exit\n')
        display, env = software_display(box, stack, options=("r", "-ardelay", "300", "-arinterval", "50"))
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace))
        wire = LiveWire(box.home / "viewer.sock", endpoint).start(box, stack)
        proc, log = stack.enter_context(box.child("go-to-viewer", viewer, "--socket", wire.path,
                                                  "--board", board, "--no-recent", env=env))
        window = Window(box, display, proc)

        def objects():
            return rpc(endpoint, "board.get", board=board)["objects"]

        def code_ids():
            return {obj["id"] for obj in objects() if obj["type"] == "code"}

        def exchange(start, method, reply_kind="reply"):
            records = wire.records()[start:]
            requests = [msg for _, kind, msg in records if kind == "request" and msg["method"] == method]
            require(len(requests) == 1, f"expected one {method} request, got {len(requests)}")
            request, = requests
            replies = [msg for _, kind, msg in records if kind == reply_kind and msg["id"] == request["id"]]
            require(len(replies) == 1, f"expected one {reply_kind} for {method}, got {len(replies)}")
            return request["params"], replies[0]

        def only_tile(kind):
            tiles = [obj for obj in objects() if obj["type"] == kind]
            require(len(tiles) == 1, f"expected one host {kind} tile, got {len(tiles)}")
            return tiles[0]

        def press(key):
            window.xdo("key", key)

        def type_text(text):
            window.xdo("type", "--clearmodifiers", text)

        def click(x, y):
            window.xdo("mousemove", "--window", window.id, round(x), round(y), "click", 1)

        def shot(label, check):
            return frame(window, receipt, f"go-to-{label}", check, time.monotonic())

        def picker(label, rows, *, typed=None, changed_from=()):
            def check(image):
                state = switcher_state(window, image)
                require(state is not None and len(state["rows"]) == rows
                        and state["focused"] == (0 if rows else None),
                        f"expected {rows} choices with the first focused, got {state}")
                if typed is not None:
                    state["typed_ink"] = typed_ink(image, state)
                    require((state["typed_ink"] > 0) == typed, "unexpected query text")
                if changed_from:
                    left, _, right, _ = state["panel"]
                    top, bottom = state["rows"][0]
                    subtitle = (left + 14, (top + bottom) // 2, right - 14, bottom - 3)
                    require(all(not identical(image.crop(subtitle), prior.crop(subtitle)) for prior in changed_from),
                            "the source row's status did not change")
                return state
            return shot(label, check)

        def landed(label, w, h, *, original=None, typing=False):
            def check(image):
                require(not scrimmed(window, image), "a dialog still covers the board")
                dock_top = prompt_dock_top(image, window.canvas_height)
                rect = original or ((window.width - w) / 2, (dock_top - h) / 2, w, h)
                return walkthrough_stop_pixels(image, rect, dock_top, "ring" if typing else "selected")
            return shot(label, check)

        def pty_took(text):
            type_text(text)
            press("Return")
            typed_lines.append(text)

            def check():
                actual = input_log.read_text().splitlines()
                require(actual == typed_lines, f"PTY got {actual!r}, expected {typed_lines!r}")
            until(f"PTY got only {text!r} after the previous markers", proc, check)
            detail["pty_input"] = typed_lines.copy()

        def held_letter_handoff(marker, *, commit, keys="ctrl+p"):
            press(keys)
            picker(f"{marker}-opened", 2, typed=False)
            press("g")
            picker(f"{marker}-single-letter", 2, typed=True)
            press("BackSpace")
            window.xdo("keydown", "g")
            try:
                label = f"{marker}-repeating"
                picker(label, 1, typed=True)
                if commit:
                    top, bottom = receipt["frames"][f"go-to-{label}"]["rows"][0]
                    click(window.width / 2, (top + bottom) / 2)
                else:
                    click(925, 110)
                landed(f"{marker}-while-held", w, h, original=None if commit else terminal_rect, typing=True)
                time.sleep(SETTLE_S)
            finally:
                window.xdo("keyup", "g")
            pty_took(f"g-{marker}")

        def code_choice(label, query, keys="ctrl+p"):
            press(keys)
            type_text(query)
            return picker(label, 1)

        def refused_code(label, query, error, origin):
            before_ids = code_ids()
            candidate = code_choice(f"{label}-candidate", query)
            start = len(wire.records())
            wire.gate_next_reply("code.validate_location")
            press("Return")
            _, reply = until(query, proc, lambda: exchange(start, "code.validate_location", "held"))
            require(reply.get("ok") is False and reply["error"]["code"] == error,
                    f"{query}: unexpected preflight reply: {reply}")
            pending = picker(f"{label}-pending", 1, changed_from=(candidate,))
            wire.release()
            picker(f"{label}-unavailable", 1, changed_from=(candidate, pending))
            press("Escape")
            landed(f"{label}-kept-origin", w, h, original=origin)
            require(code_ids() == before_ids and not any(
                kind == "request" and msg["method"] == "object.create" for _, kind, msg in wire.records()[start:]
            ), f"{query}: rejected preflight still created a tile")
            return error

        until("empty Go to board", proc, lambda: require("board.get loaded " in log.read_text(), "not loaded"))
        shot("empty-board", lambda image: footer(window, image))
        press("ctrl+t")
        terminal = until("created terminal", proc, lambda: only_tile("terminal"))
        x, y, w, h = terminal_rect = tuple(terminal["frame"][key] for key in "xywh")
        # "g" matches both titles, but only the terminal can match the repeating query.
        rpc(endpoint, "object.update", board=board, id=terminal["id"], props=dict(title="Terminal " + "g" * 96))
        crop = tuple(map(round, (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)))
        shot("ready-terminal", lambda image: dict(prompt_pixels=terminal_glyphs(
            image, crop, TERMINAL_PROMPT).histogram()[255]))
        click(x + w / 2, y + h / 2)
        # The note starts offscreen, but the terminal stays visible when the note is centered.
        props, scope = setup_scope("note", dict(title="Landing note"))
        rpc(endpoint, "object.create", board=board, type="note", overlap="allow",
            frame=dict(x=980, y=180, w=280, h=140), props=props, **scope)

        # A typing terminal keeps Ctrl+P; Shift gives it to the board.
        press("ctrl+shift+p")
        picker("escape-restored-opened", 2)
        type_text("landing")
        picker("escape-restored-filtered", 1)
        press("Escape")
        pty_took("escape-restored")
        held_letter_handoff("held-letter-click-away", commit=False, keys="ctrl+shift+p")

        press("ctrl+shift+p")
        picker("open-from-terminal", 2)
        type_text("unmatched")
        picker("unmatched-query", 0)
        press("ctrl+shift+p")
        type_text("landing")
        picker("find-landing", 1)
        press("Return")
        landed("centered-note", 280, 140)
        press("ctrl+bracketleft")
        landed("back-to-terminal-without-typing", w, h, original=terminal_rect)
        press("slash")
        picker("slash-opens-find-after-back", 2)
        type_text(location)
        picker("slash-find-does-not-offer-a-file", 0)
        press("Escape")
        press("ctrl+bracketright")
        landed("forward-to-note", 280, 140)
        held_letter_handoff("held-letter-click-commit", commit=True)
        press("ctrl+Escape")
        press("ctrl+bracketleft")
        landed("back-from-click-commit-to-note", 280, 140)

        click(166, window.height - 10)
        rows = until("View menu", proc, lambda: view_menu_rows(window, window.capture()))
        require(rows, "View menu has no commands")
        click(185, rows[0])  # View's first command is Go to.
        picker("menu-opens-go-to", 2)
        type_text("terminal")
        picker("find-ready-terminal", 1)
        window.xdo("keydown", "Return", "sleep", HOLD_S, "keyup", "Return")
        pty_took("held-return-did-not-type")

        code_choice("single-code-destination", location, "ctrl+shift+p")
        press("Return")
        code = until("created Code destination", proc, lambda: only_tile("code"))
        props = code["props"]
        require(box.cwd / props["path"] == source and props["range"] == dict(start=line, end=line),
                f"wrong host Code location: {props}")
        preview = rpc(endpoint, "code.preview", board=board, id=code["id"])
        require((preview["highlightStart"], preview["highlightEnd"]) == (line, line)
                and preview["lines"][line - preview["startLine"]] == f"row_{line} = {line}",
                f"host Code preview did not land at {location}")
        detail["code"] = dict(path=source.name, line=line)
        code_w, code_h = (code["frame"][key] for key in "wh")
        landed("new-code-selected", code_w, code_h)
        press("ctrl+bracketleft")
        landed("back-from-new-code-to-terminal", w, h)
        press("ctrl+bracketright")
        landed("forward-to-new-code", code_w, code_h)
        code_choice("repeat-created-code-destination", location)
        start = len(wire.records())
        press("Return")
        _, repeat = until("repeat validation", proc, lambda: exchange(start, "code.validate_location"))
        require(repeat["result"]["matches"] == {code["id"]: code["rev"]}, "repeat did not match the strict create")
        landed("repeat-created-code-selected", code_w, code_h)
        require(code_ids() == {code["id"]} and not any(
            kind == "request" and msg["method"] == "object.create" for _, kind, msg in wire.records()[start:]
        ), "repeat Go to created another Code tile")
        detail["repeat_code_id"] = code["id"]

        press("ctrl+p")
        type_text("landing")
        picker("find-note-before-delayed-code", 1)
        press("Return")
        landed("note-before-delayed-code", 280, 140)
        delayed_location = f"{delayed_source.name}:1"
        candidate = code_choice("delayed-code-destination", delayed_location)
        start = len(wire.records())
        wire.gate_next_reply("object.create")
        press("Return")
        request, reply = until("strict Code create reply", proc, lambda: exchange(start, "object.create", "held"))
        require(request.get("requireLocation") is True and request["type"] == "code" and request["board"] == board
                and reply.get("ok") is True, f"gate did not catch a successful strict Code create: {reply}")
        picker("delayed-code-opening", 1, changed_from=(candidate,))
        delayed_code = reply["result"]["object"]
        require(box.cwd / delayed_code["props"]["path"] == delayed_source
                and delayed_code["props"]["range"] == dict(start=1, end=1), "created the wrong delayed Code destination")
        press("Escape")
        press("ctrl+p")
        type_text("terminal")
        picker("find-terminal-while-code-reply-held", 1)
        press("Return")
        terminal_landing = "newer-terminal-before-late-reply"
        landed(terminal_landing, w, h, typing=True)
        pty_took("typing-before-late-reply")

        refresh_start = len(wire.records())
        wire.release()
        _, refresh = until("board refresh after delayed Code creation", proc,
                           lambda: exchange(refresh_start, "board.get"))
        require(any(obj["id"] == delayed_code["id"] for obj in refresh["result"]["objects"]),
                "viewer did not receive the created tile")
        # The later host move must paint after the edit verdict, not on a frame from before the reply.
        shift = (-16, 0)
        rpc(endpoint, "object.update", board=board, id=terminal["id"],
            frame=dict(zip("xywh", translated(terminal_rect, shift))))
        moved_terminal_rect = translated(receipt["frames"][f"go-to-{terminal_landing}"]["stop_rect"], shift)
        landed("newer-terminal-after-late-reply", w, h, original=moved_terminal_rect, typing=True)
        pty_took("typing-after-late-reply")
        press("ctrl+Escape")
        detail["late_code"] = delayed_location

        refused_path = "~/../justfile"
        refused = rpc(endpoint, "object.create", board=board, type="code", overlap="allow",
                      frame=dict(x=1400, y=800, w=600, h=380), props=dict(path=refused_path))["object"]
        require(refused["props"]["path"] == refused_path and "range" not in refused["props"],
                "ordinary Code create did not preserve the refused unranged path")
        rpc(endpoint, "code.preview", board=board, id=refused["id"], error="refused")
        saved = rpc(endpoint, "object.create", board=board, type="code", overlap="allow",
                    frame=dict(x=2200, y=800, w=440, h=280), props=dict(path="./justfile"))["object"]
        require(saved["props"]["path"] == "./justfile", "ordinary Code create did not preserve its spelling")
        require(refused["z"] < saved["z"] and refused["frame"]["w"] != saved["frame"]["w"],
                "refused Code must come first and have a different selection outline")
        revision = rpc(endpoint, "board.get", board=board)["revision"]
        until("viewer loaded the ordinary Code tile", proc, lambda: require(
            f"board.get loaded board={board} revision={revision} " in log.read_text(), "not yet"))
        (box.cwd / "alias").symlink_to(reuse_source)
        detail["refused_code"] = {
            query: refused_code(label, query, error, moved_terminal_rect)
            for label, query, error in (("missing-code", "makefile:1", "not_found"),
                                        ("out-of-range-code", "justfile:2", "invalid_params"),
                                        ("refused-code-alias", "alias:1", "refused"))
        }
        existing = code_ids()
        reuse_w, reuse_h = (saved["frame"][key] for key in "wh")
        reused = ((window.width - reuse_w) / 2, (window.canvas_height - reuse_h) / 2, reuse_w, reuse_h)
        detail["reused_code"] = {}
        for label, query in (("plain", "justfile:1"), ("dotted", "./justfile:1")):
            code_choice(f"reuse-code-{label}-destination", query)
            start = len(wire.records())
            press("Return")
            _, reply = until(f"valid Code reuse preflight for {query}", proc,
                             lambda: exchange(start, "code.validate_location"))
            require(reply.get("ok") is True and reply["result"]["path"] == str(reuse_source),
                    f"reuse preflight did not normalize {query}: {reply}")
            landing = "host-refused-code-reuse-selected" if label == "plain" else f"reused-code-{label}-selected"
            landed(landing, reuse_w, reuse_h, original=reused)
            require(code_ids() == existing and rpc(endpoint, "board.get", board=board)["revision"] == revision
                    and not any(kind == "request" and msg["method"] == "object.create"
                                for _, kind, msg in wire.records()[start:]),
                    f"{query}: reusing {saved['id']} wrote to the board")
            detail["reused_code"][query] = saved["id"]
            if label == "plain":
                detail["host_refused_code_reuse"] = dict(
                    path=refused_path, refused_id=refused["id"], preview_error="refused",
                    query=query, selected_id=saved["id"], frame=f"go-to-{landing}.png")
                press("ctrl+bracketleft")
                landed("back-from-ordinary-code-to-terminal", w, h, original=moved_terminal_rect)

        code_choice("concurrent-code-destination", f"{source.name}:1")
        start = len(wire.records())
        wire.gate_next_reply("code.validate_location")
        press("Return")
        _, empty = until("held empty Code verdict", proc,
                         lambda: exchange(start, "code.validate_location", "held"))
        require(empty["result"]["matches"] == {}, "another line must not match the first tile")
        winner = rpc(endpoint, "object.create", board=board, type="code", overlap="allow",
                     frame=dict(x=3300, y=800, w=360, h=220),
                     props=dict(path=source.name, range=dict(start=1, end=1)))["object"]
        wire.release()
        _, conflict = until("strict Code create conflict", proc, lambda: exchange(start, "object.create"))
        require(conflict.get("error", {}).get("code") == "conflict", f"strict create reply: {conflict}")

        def recovered():
            verdicts = [msg["result"]["matches"] for _, kind, msg in wire.records()[start:]
                        if kind == "reply" and msg["id"] == empty["id"]]
            require(verdicts == [{}, {winner["id"]: winner["rev"]}], f"wrong recovery verdicts: {verdicts}")

        until("winning Code tile revalidation", proc, recovered)
        require(code_ids() == existing | {winner["id"]}, "conflict left a duplicate tile")
        detail["concurrent_code"] = dict(error="conflict", winner=winner["id"])
        win_w, win_h = (winner["frame"][key] for key in "wh")
        win_rect = ((window.width - win_w) / 2, (window.canvas_height - win_h) / 2, win_w, win_h)
        landed("concurrent-code-winner-selected", win_w, win_h, original=win_rect)
        window.quit()
        save()


def run_capture_set(args):
    box = None
    try:
        with scratch_dir(args.scratch_parent) as temp, Sandbox(temp, None) as box:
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
        with scratch_dir(args.scratch_parent) as temp, Sandbox(temp, args.out) as box:
            proof(box, args.viewer.resolve(strict=True), args.easld.resolve(strict=True), receipt, save)
        require(not temp.exists(), f"private proof scratch was not removed: {temp}")
        if args.terminal or args.terminal_regressions:
            receipt["terminal"]["scratch_removed"] = True
        if args.notes_only:
            receipt["note_tiles"]["scratch_removed"] = True
        if args.changes_only:
            receipt["changes_tiles"]["scratch_removed"] = True
        if args.browser_only:
            receipt["browser_tiles"]["scratch_removed"] = True
        if args.html_video:
            receipt["html_video"]["scratch_removed"] = True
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
    modes.add_argument("--connect", action="store_true",
                       help="connect to private SSH hosts from the launcher, switch hosts and reopen a recent host")
    modes.add_argument("--answer", action="store_true",
                       help="answer open asks from the drawer, over a socket and over --ssh, instead")
    modes.add_argument("--switcher", action="store_true",
                       help="start without --board on an empty host, then switch its open boards from the switcher")
    modes.add_argument("--find-inspect", action="store_true",
                       help="find and jump to objects, and inspect them read-only, on a board and a 600-object one")
    modes.add_argument("--walkthrough", action="store_true",
                       help="prove authored board steps, geometric navigation, history and typing on private X11")
    modes.add_argument("--go-to", action="store_true",
                       help="prove Go to, jump history, terminal typing and host Code jumps on private X11")
    modes.add_argument("--edit", action="store_true",
                       help="move and resize canvas objects, and undo and redo, over a socket and over --ssh")
    modes.add_argument("--notes", action="store_true",
                       help="create, edit and delete notes, and undo and redo, over a socket and over --ssh")
    modes.add_argument("--note-link-keys", action="store_true",
                       help="prove Markdown link keyboard focus and safe return to canvas shortcuts")
    modes.add_argument("--multiselect", action="store_true",
                       help="replay marquee, batch move and delete, and group and ungroup against a private easld")
    modes.add_argument("--draw-tools", action="store_true",
                       help="replay the drawing and Move tools, and undo and redo, against a private easld")
    modes.add_argument("--images", action="store_true",
                       help="prove real daemon Image tile pixels, camera, edits and idle over a socket and relay")
    modes.add_argument("--html-video", action="store_true",
                       help="prove refreshed HTML/video snapshots, fallback, responsiveness and idle on X11")
    modes.add_argument("--code", action="store_true",
                       help="prove live Code tile pixels, wheel ownership, preview windows and idle on X11")
    modes.add_argument("--notes-only", action="store_true",
                       help="prove live rich Markdown note pixels, content scrolling and idle over a socket and relay")
    modes.add_argument("--changes-only", action="store_true",
                       help="prove live git diff pixels in Changes tiles, wheel scrolling, fallback and idle on X11")
    modes.add_argument("--browser-only", action="store_true",
                       help="prove live Browser tile pixels, input, stream lifecycle, fallback and idle on X11")
    modes.add_argument("--terminal", action="store_true",
                       help="prove live owned terminal input, resize, scrollback and cleanup on private X11")
    modes.add_argument("--terminal-regressions", action="store_true",
                       help="prove terminal wheel ownership, split socket, retry and footer on private X11")
    parser.add_argument("--zmx", type=Path, default=Path.home() / ".local/bin/zmx",
                        help="absolute path to the real zmx executable for terminal proofs")
    parser.add_argument("--answer-case", action="append", choices=list(ANSWER_CASES),
                        help="with --answer, run only this case, in its own host and viewer; repeatable")
    parser.add_argument("--scratch-parent", type=Path, default=Path("/tmp"),
                        help="the existing directory to make the private scratch directory in; default /tmp")
    args = parser.parse_args()
    for flag in ("viewer", "easld", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    if (args.terminal or args.terminal_regressions or args.go_to) and not args.zmx.is_absolute():
        parser.error("--zmx must be an absolute path")
    if args.answer_case and not args.answer:
        parser.error("--answer-case goes only with --answer")
    if not (args.scratch_parent.is_absolute() and args.scratch_parent.is_dir()):
        parser.error("--scratch-parent must be the absolute path of an existing directory")
    room = SOCKET_PATH_MAX - len(LONGEST_SOCKET)
    if (length := len(os.fsencode(args.scratch_parent))) > room:
        parser.error(f"--scratch-parent is {length} bytes long, and the proof's sockets under it would pass the "
                     f"{SOCKET_PATH_MAX} bytes that a Unix socket's path holds: name a directory of at most {room} "
                     "bytes, such as /tmp")
    isolate()
    if args.capture_set:
        run_capture_set(args)
        return
    if args.perf:
        record(args, prove_perf, "600-object pan and zoom budget", {"ok": False}, "manifest.json")
        return
    if args.connect:
        record(args, prove_connect, "host launcher, switching and recents journey",
               {"ok": False, "frames": {}}, "receipt.json")
        return
    if args.walkthrough:
        record(args, prove_walkthrough, "board walkthrough navigation and typing",
               {"ok": False, "frames": {}, "walkthrough": {}}, "receipt.json")
        return
    if args.go_to:
        def go_to(*proof):
            prove_go_to(*proof, zmx=args.zmx.resolve(strict=True))

        record(args, go_to, "Go to, terminal typing and host Code jumps",
               {"ok": False, "frames": {}, "go_to": {}}, "receipt.json")
        return
    if args.edit:
        record(args, prove_edit, "canvas move, resize, undo and redo journeys",
               {"ok": False, "frames": {}, "edit": {}}, "receipt.json")
        return
    if args.notes:
        record(args, prove_notes, "note create, edit, delete, undo and redo journeys",
               {"ok": False, "frames": {}, "notes": {}}, "receipt.json")
        return
    if args.note_link_keys:
        record(args, prove_note_link_keys, "Markdown note link keyboard ownership",
               {"ok": False, "frames": {}}, "receipt.json")
        return
    if args.notes_only:
        record(args, prove_note_tiles, "live Markdown note pixels, content scrolling and idle",
               {"ok": False, "frames": {}, "note_tiles": {}, "timing": {
                   "wheel_to_frame_ms": "X11 button dispatch to changed note pixels after XDamage; includes dispatch and capture",
                   "stalls_ge_50ms": "timed wheel ticks without changed note pixels strictly before 50 ms",
               }}, "receipt.json")
        return
    if args.changes_only:
        record(args, prove_changes_tiles, "live Changes tile diffs, content scrolling, fallback and idle",
               {"ok": False, "frames": {}, "changes_tiles": {}, "timing": {
                   "wheel_to_frame_ms": "X11 button dispatch to changed diff pixels after XDamage; includes dispatch and capture",
                   "stalls_ge_50ms": "timed wheel ticks without changed diff pixels strictly before 50 ms",
               }}, "receipt.json")
        return
    if args.browser_only:
        record(args, prove_browser_tiles, "live Browser tile streams, input, fallback and idle",
               {"ok": False, "frames": {}, "browser_tiles": {}, "timing": {
                   "response_ms": "wheel or dialog dispatch to matching X11 pixels after XDamage; includes the private transport",
                   "stalls_ge_50ms": "timed dispatches without matching X11 pixels strictly before 50 ms",
               }}, "receipt.json")
        return
    if args.multiselect:
        record(args, prove_multiselect, "multiselect, batch editing and groups journey",
               {"ok": False, "frames": {}, "multiselect": {}}, "receipt.json")
        return
    if args.draw_tools:
        record(args, prove_draw_tools, "drawing and Move tools journey",
               {"ok": False, "frames": {}, "draw_tools": {}}, "receipt.json")
        return
    if args.images:
        record(args, prove_images, "real Image tile pixels, tiers, edits and idle",
               {"ok": False, "frames": {}, "images": {}}, "receipt.json")
        return
    if args.html_video:
        record(args, prove_html_video, "visible HTML and video snapshots, fallback and idle",
               {"ok": False, "frames": {}, "html_video": dict(
                   stalls_ge_50ms=0, response_ms={}, response_damage_events=0)}, "receipt.json")
        return
    if args.code:
        record(args, prove_code, "live Code tile pixels, content scrolling and idle",
               {"ok": False, "frames": {}, "code": {}}, "receipt.json")
        return
    if args.terminal or args.terminal_regressions:
        replay = prove_terminal_regressions if args.terminal_regressions else prove_terminal

        def terminal(*proof):
            replay(*proof, zmx=args.zmx.resolve(strict=True))

        done = ("terminal wheel, split socket, retry and footer regressions"
                if args.terminal_regressions else "real owned terminal journey")
        record(args, terminal, done, {"ok": False, "frames": {}, "terminal": {}}, "receipt.json")
        return
    if args.answer:
        def answers(*proof):
            prove_answers(*proof, cases=args.answer_case)

        record(args, answers, "drawer ask-answer journeys", {"ok": False, "frames": {}, "answers": {}}, "receipt.json")
        return
    proof, done = ((prove_drawer, "Needs-you drawer journey") if args.drawer
                   else (prove_ssh, "ssh relay journey") if args.ssh
                   else (prove_switcher, "board switcher journey") if args.switcher
                   else (prove_find_inspect, "find and inspector journey") if args.find_inspect
                   else (prove, "native X11 screenshots and API receipt"))
    record(args, proof, done, {"ok": False, "frames": {}, "viewers": {}, "timing": {
        "first_verified_capture_ms": "viewer launch or input dispatch to first matching X11 window capture; includes capture and retry overhead",
        "viewer_board_get_ms": "viewer diagnostic for reading and decoding board.get",
        "before_board_get_ms / after_board_get_ms": "independent Unix socket round trip to board.get",
    }}, "receipt.json")


if __name__ == "__main__":
    main()
