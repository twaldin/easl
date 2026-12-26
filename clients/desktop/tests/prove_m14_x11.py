#!/usr/bin/env python3
"""Prove M14 on private X11, easld and zmx: image files as they are, dropped files, and images in terminals.
Record PNGs, input latency, idle damage and receipt.json."""

import argparse
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import shlex
import signal
from statistics import median
import subprocess
import sys
import time

sys.dont_write_bytecode = True

from PIL import Image, ImageDraw
from PIL.PngImagePlugin import PngInfo

import prove_m10_x11 as m10
import prove_m11_x11 as m11
import prove_m12_x11 as m12
import prove_m13_x11 as m13
from prove_x11 import (config_dir, go_to_state,
    SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, rpc,
    sha256, software_display, terminal_damage, terminal_glyphs, until,
)

RED, GREEN, BLUE, GOLD = (220, 40, 40), (40, 180, 90), (40, 90, 220), (230, 170, 40)
SPAN = (280, 170)
INPUTS = 60
STALL_MS = 50
TARGET = "proof@remote-host"
# A login shell on the "remote" host. `ssh -G` reads configuration only, so the real client answers it.
FAKE_SSH = """#!/bin/sh
for word; do [ "$word" != -G ] || exec /usr/bin/ssh "$@"; done
while [ "$1" != -- ]; do shift; done
shift 2
printf '%s\\n' "$(printf %s "$*" | tr '\\n' ' ')" >> {calls}
HOME={home} exec /bin/sh -c "$*"
"""
# A program that drags the files `argv[2:]` onto the window `argv[1]` at `X`,`Y` of the root, by XDND version 5.
DRAG = r'''
import ctypes, os, sys, time
x = ctypes.CDLL("libX11.so.6")
ulong, ptr, num = ctypes.c_ulong, ctypes.c_void_p, ctypes.c_int
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ptr, [ctypes.c_char_p]
x.XDefaultRootWindow.restype, x.XDefaultRootWindow.argtypes = ulong, [ptr]
x.XCreateSimpleWindow.restype, x.XCreateSimpleWindow.argtypes = ulong, [ptr, ulong, num, num, num, num, num, ulong, ulong]
x.XInternAtom.restype, x.XInternAtom.argtypes = ulong, [ptr, ctypes.c_char_p, num]
x.XSetSelectionOwner.argtypes = [ptr, ulong, ulong, ulong]
x.XChangeProperty.argtypes = [ptr, ulong, ulong, ulong, num, num, ctypes.c_char_p, num]
x.XSendEvent.argtypes = [ptr, ulong, num, ctypes.c_long, ptr]
x.XNextEvent.argtypes = [ptr, ptr]
x.XPending.argtypes = x.XFlush.argtypes = [ptr]

class Request(ctypes.Structure):
    _fields_ = [("type", num), ("serial", ulong), ("send", num), ("display", ptr), ("owner", ulong),
                ("requestor", ulong), ("selection", ulong), ("target", ulong), ("property", ulong), ("time", ulong)]

class Notify(ctypes.Structure):
    _fields_ = [("type", num), ("serial", ulong), ("send", num), ("display", ptr), ("requestor", ulong),
                ("selection", ulong), ("target", ulong), ("property", ulong), ("time", ulong)]

class Message(ctypes.Structure):
    _fields_ = [("type", num), ("serial", ulong), ("send", num), ("display", ptr), ("window", ulong),
                ("kind", ulong), ("format", num), ("data", ctypes.c_long * 5)]

target, at, files = int(sys.argv[1]), [int(v) for v in sys.argv[2].split(",")], sys.argv[3:]
d = x.XOpenDisplay(None)
own = x.XCreateSimpleWindow(d, x.XDefaultRootWindow(d), 0, 0, 1, 1, 0, 0, 0)
atom = lambda name: x.XInternAtom(d, name, 0)
selection, uris = atom(b"XdndSelection"), atom(b"text/uri-list")
x.XSetSelectionOwner(d, selection, own, 0)
listed = "".join(f"file://{f}\r\n" for f in files).encode()

def tell(kind, *data):
    event = Message(type=33, send=1, display=d, window=target, kind=atom(kind), format=32,
                    data=(ctypes.c_long * 5)(own, *data))
    x.XSendEvent(d, target, 0, 0, ctypes.byref(ctypes.create_string_buffer(bytes(event), 192)))
    x.XFlush(d)

def serve(seconds, until=None):
    end, event = time.monotonic() + seconds, (ctypes.c_long * 24)()
    while time.monotonic() < end:
        if not x.XPending(d):
            time.sleep(.002)
            continue
        x.XNextEvent(d, event)
        kind = num.from_buffer(event).value
        if kind == 30:
            ask = Request.from_buffer_copy(event)
            x.XChangeProperty(d, ask.requestor, ask.property, uris, 8, 0, listed, len(listed))
            told = Notify(type=31, send=1, display=d, requestor=ask.requestor, selection=ask.selection,
                          target=ask.target, property=ask.property, time=ask.time)
            x.XSendEvent(d, ask.requestor, 0, 0, ctypes.byref(ctypes.create_string_buffer(bytes(told), 192)))
            x.XFlush(d)
        elif kind == 33 and Message.from_buffer_copy(event).kind == until:
            return True
    return until is None

tell(b"XdndEnter", 5 << 24, uris, 0, 0)
for step in range(4):
    tell(b"XdndPosition", 0, at[0] << 16 | at[1], 0, atom(b"XdndActionCopy"))
    serve(.05)
gate = os.getenv("EASL_PROOF_DND_GATE")
if gate:
    end = time.monotonic() + 15
    while not os.path.exists(gate) and time.monotonic() < end:
        serve(.05)
    if not os.path.exists(gate):
        sys.exit("the test never released the drag")
    if open(gate).read() == "leave":
        tell(b"XdndLeave", 0, 0, 0, 0)
        sys.exit()
tell(b"XdndDrop", 0, 0, 0, 0)
if not serve(3, atom(b"XdndFinished")):
    sys.exit("the window never finished the drop")
'''


def near(actual, expected, slack=14):
    return all(abs(a - b) <= slack for a, b in zip(actual, expected))


def halves(size, first, second, *, vertical=False):
    image = Image.new("RGB", size, first)
    w, h = size
    ImageDraw.Draw(image).rectangle((0, h // 2, w, h) if vertical else (w // 2, 0, w, h), fill=second)
    return image


def write_images(root):
    shots = root / "shots"
    shots.mkdir()
    srgb = PngInfo()
    srgb.add(b"sRGB", b"\0")
    halves((1600, 1000), RED, BLUE).save(shots / "screenshot.png", pnginfo=srgb)
    halves((96, 64), GREEN, GOLD).save(shots / "small.png")
    turned = Image.Exif()
    turned[0x112] = 6
    halves((900, 600), RED, GREEN).save(shots / "phone.jpg", exif=turned, quality=95)
    halves((400, 240), BLUE, GOLD).convert("P", palette=Image.Palette.ADAPTIVE).save(shots / "loop.gif")
    halves((500, 300), GOLD, RED).save(shots / "chart.webp", lossless=True)
    (shots / "diagram.svg").write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="400" height="240">'
        '<rect width="200" height="240" fill="rgb(40,180,90)"/><rect x="200" width="200" height="240" fill="rgb(40,90,220)"/></svg>')
    return shots


# Path, its left (or top) and right (or bottom) color, and its size when it stops short of the tile.
ORIGINALS = (("screenshot.png", RED, BLUE, None), ("small.png", GREEN, GOLD, (96, 64)), ("phone.jpg", RED, GREEN, "turned"),
             ("loop.gif", BLUE, GOLD, None), ("chart.webp", GOLD, RED, None), ("diagram.svg", GREEN, BLUE, None))


def tile_body(rect, caption=False):
    x, y, w, h = rect
    return x + 1, y + 1 + TILE_HEADER, w - 2, h - TILE_HEADER - 2 - (24 if caption else 0)


def image_grid(proof):
    return {name: proof.create("image", (292 * (i % 3), 182 * (i // 3), *SPAN), path=f"shots/{name}",
                               title=name, **(dict(caption="Revenue by week") if name == "screenshot.png" else {}))
            for i, (name, *_) in enumerate(ORIGINALS)}


def originals(proof, tiles):
    require(proof.camera[0] == 1, f"the image grid must paint at 100%, not {proof.camera}")

    def check(im):
        found = {}
        for name, first, second, shape in ORIGINALS:
            x, y, w, h = tile_body(proof.rect(tiles[name]), name == "screenshot.png")
            cx, cy = x + w / 2, y + h / 2
            points = ((cx, cy - 40), (cx, cy + 40)) if shape == "turned" else ((cx - 24, cy), (cx + 24, cy))
            colors = [im.getpixel(tuple(map(round, p))) for p in points]
            require(near(colors[0], first) and near(colors[1], second), f"{name} painted {colors}, not {(first, second)}")
            if isinstance(shape, tuple):
                outside = im.getpixel((round(cx + shape[0] / 2 + 6), round(cy)))
                require(max(outside) < 60, f"{name} was scaled past its own {shape}: {outside}")
            found[name] = dict(points=points, colors=colors)
        x, y, w, h = proof.rect(tiles["screenshot.png"])
        m11.words(im, (x + 4, y + h - 26, x + w - 4, y + h - 2), "Revenue by week")
        return dict(tiles=found)

    return check


def shown_text(im, rect):
    x, y, w, h = rect
    return " ".join(text for text, _ in m10.text_lines(im, (x + 4, y + TILE_HEADER, x + w - 4, y + h - 4)))


def latency(proof, label, inputs=INPUTS):
    """The time from asking xdotool for a pan key until the window redraws, and how long of it the viewer's
    main thread ran, or waited for a busy host to run it."""
    win, times, ran, waited = proof.window, [], [], []
    schedstat = Path(f"/proc/{win.process.pid}/schedstat")

    def main_thread():
        return [int(ns) / 1e6 for ns in schedstat.read_text().split()[:2]]

    with terminal_damage(win) as damage:
        for n in range(inputs):
            damage()
            before = main_thread()
            began = time.perf_counter()
            win.xdo("key", "Right" if n % 2 == 0 else "Left")
            while not damage():
                require(time.perf_counter() - began < 2, f"{label}: input {n} never redrew")
                time.sleep(.0005)
            times.append((time.perf_counter() - began) * 1000)
            cpu, wait = (after - since for after, since in zip(main_thread(), before))
            ran.append(cpu)
            waited.append(wait)
            time.sleep(.03)
    return dict(inputs=inputs, median_ms=round(median(times), 2), max_ms=round(max(times), 2),
                at_or_above_50_ms=sum(t >= STALL_MS for t in times), main_thread_ran_max_ms=round(max(ran), 2),
                main_thread_waited_max_ms=round(max(waited), 2),
                stalls=sum(t - wait >= STALL_MS for t, wait in zip(times, waited)))


def idle(proof):
    with terminal_damage(proof.window) as damage:
        damage()
        windows = [m13.idle_window(proof.window, damage) for _ in range(3)]
    require(not any(sample["damage_events"] for sample in windows), f"the idle board redrew: {windows}")
    return dict(damage_events=0, main_cpu_ns=[sample["main_cpu_ns"] for sample in windows],
                voluntary_slices=[sample["voluntary_slices"] for sample in windows])


def drag(proof, point, *files):
    win = proof.window
    geometry = dict(line.split("=") for line in win.xdo("getwindowgeometry", "--shell", win.id).decode().split())
    at = f"{int(geometry['X']) + round(point[0])},{int(geometry['Y']) + round(point[1])}"
    # GPUI asks the server where the pointer is, as a real drag moves it.
    proof.move((round(point[0]), round(point[1])))
    done = subprocess.run((sys.executable, "-c", DRAG, win.id, at, *map(str, files)), env=win.env, cwd=proof.box.cwd,
                          capture_output=True, text=True, timeout=10)
    require(done.returncode == 0, f"drag failed: {done.stderr}")


def new_objects(proof, before, count):
    def check():
        added = [obj for id, obj in proof.objects().items() if id not in before]
        require(len(added) == count, f"expected {count} new objects, got {added}")
        return sorted(added, key=lambda obj: obj["props"].get("path", ""))
    return proof.wait(f"{count} new objects", check)


def prove_drops(proof, root, outside):
    before = proof.objects()
    win = proof.window
    point = (60, 420)
    drag(proof, point, root / "shots/small.png", root / "src/main.rs", root / "clip.mov")
    added = new_objects(proof, before, 3)
    require([(o["type"], o["props"]["path"]) for o in added] ==
            [("video", "clip.mov"), ("image", "shots/small.png"), ("code", "src/main.rs")], f"dropped as {added}")
    frames = [o["frame"] for o in proof.objects().values()]
    require(all(a is b or a["x"] + a["w"] <= b["x"] or b["x"] + b["w"] <= a["x"] or a["y"] + a["h"] <= b["y"]
                or b["y"] + b["h"] <= a["y"] for a in frames for b in frames), f"dropped tiles overlap: {frames}")
    proof.shot("drop-opened", lambda im: m11.reading(im, m13.footer(win), "Opened 3 files."))
    proof.press("ctrl+z")
    proof.wait("one undo removes the drop", lambda: require(proof.objects().keys() == before.keys(), "still there"))
    proof.home()
    drag(proof, point, outside)
    proof.shot("drop-outside-refused",
               lambda im: m11.reading(im, m13.footer(win), "Not in the board folder."))
    require(proof.objects().keys() == before.keys(), "a file outside the root made a tile")
    return dict(types=[o["type"] for o in added], undo_steps=1)


def prove_picker(proof, tiles):
    before = proof.objects()
    proof.press("ctrl+o")
    proof.quiet()
    proof.type("shots/chart.webp")
    proof.press("Return")
    proof.quiet()
    require(proof.objects().keys() == before.keys(), "Open File duplicated an open image")
    proof.press("ctrl+o")
    proof.quiet()
    proof.type("other.png")


    def picker(im):
        state = go_to_state(proof.window, im)
        require(state and len(state["rows"]) == 1, f"Open File does not list the one image: {state}")
        return state

    proof.shot("open-file-picker", picker)
    proof.press("Return")
    opened, = new_objects(proof, before, 1)
    require((opened["type"], opened["props"]["path"]) == ("image", "other.png"), f"Open File made {opened}")
    proof.press("ctrl+z")
    proof.wait("undo Open File", lambda: require(proof.objects().keys() == before.keys(), "still there"))
    proof.press("ctrl+o")
    proof.quiet()
    proof.type("missing.png")
    proof.press("Return")
    proof.shot("open-file-missing", lambda im: m11.reading(im, m13.footer(proof.window), "File not found."))
    require(proof.objects().keys() == before.keys(), "a missing file made a tile")


def staged(home):
    return sorted(home.glob("easl-paste-*/*/*/*"))


def prove_terminal(proof, terminal, home, cwd, image):
    """Copy the pasted image in the shell: what was typed right after the paste must land after its path."""
    win, zoom = proof.window, proof.camera[0]
    x, y, w, h = proof.rect(terminal)
    body = (x + 4, y + TILE_HEADER * zoom + 2, x + w - 4, y + h - 6)
    proof.shot("terminal-ready",
               lambda im: dict(glyphs=terminal_glyphs(im, body, TERMINAL_PROMPT, zoom).histogram()[255]))
    proof.click(x + w / 2, y + h * .7)
    subprocess.run(("xclip", "-selection", "clipboard", "-t", "image/png", "-i", str(image)), env=win.env, check=True,
                   timeout=5)
    proof.type("cp ")
    proof.press("ctrl+shift+v")
    proof.type(" pasted.png")
    proof.press("Return")
    want = sha256(image)
    proof.wait("pasted image reached the shell", lambda: require(
        (cwd / "pasted.png").is_file() and sha256(cwd / "pasted.png") == want, "no copy of the pasted image"))
    copies = staged(home)
    require(len(copies) == 1 and copies[0].stat().st_mode & 0o777 == 0o600, f"staged as {copies}")

    proof.type("cp ")
    drag(proof, (x + w / 2, y + h * .5), image.with_name("phone.jpg"))
    proof.wait("dropped image staged", lambda: require(len(staged(home)) == 2, "not staged"))
    proof.quiet()
    proof.type(" dropped.jpg")
    proof.press("Return")
    want = sha256(image.with_name("phone.jpg"))
    proof.wait("dropped image reached the shell", lambda: require(
        (cwd / "dropped.jpg").is_file() and sha256(cwd / "dropped.jpg") == want, "no copy of the dropped image"))
    return dict(staged_mode="0600", held_keys_after_path=True, staged=len(staged(home)))


def prove_link(proof, terminal):
    before = proof.objects()
    x, y, w, _ = proof.rect(terminal)
    proof.type("clear; printf 'Saved shots/loop.gif\\n'")
    proof.press("Return")
    crop = (x + 4, y + TILE_HEADER + 2, x + w - 4, y + TILE_HEADER + 60)

    def path(im):
        lines = list(m10.text_lines(im, crop))
        return m11.words(im, crop, "shots/loop.gif", lines=lines)

    proof.quiet()
    bounds = proof.wait("printed path", lambda: path(proof.window.capture()))
    # The text's own right end is on the path, whatever the OCR joined before it.
    proof.window.xdo("mousemove", "--window", proof.window.id, round(bounds[2] - 24), round((bounds[1] + bounds[3]) / 2),
                     "keydown", "ctrl", "click", 1, "keyup", "ctrl")
    opened, = new_objects(proof, before, 1)
    require((opened["type"], opened["props"]["path"]) == ("image", "shots/loop.gif"), f"the link made {opened}")
    proof.quiet()
    proof.shot("terminal-link-opened-image")
    return dict(opened=opened["type"], path=opened["props"]["path"])


def journey(box, viewer, easld, receipt, save, *, zmx, baseline):
    receipt["executables"] = {key: sha256(path) for key, path in
                              (("viewer", viewer), ("easld", easld), ("zmx", zmx), ("baseline", baseline)) if path}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, bin_dir = box.home / "desktop-config", box.home / ".local/bin"
    config_dir(config)
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = m12.Replay(box, endpoint, board, None, receipt, save)

        @contextmanager
        def launch(name, *link, binary=viewer, env=env):
            link = link or ("--socket", endpoint)
            with box.child(name, binary, *link, "--board", proof.board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                proof.quiet()
                yield
                proof.window.quit()

        root = box.scratch / "gallery"
        (root / "src").mkdir(parents=True)
        shots = write_images(root)
        (root / "src/main.rs").write_text("fn main() {\n    println!(\"dropped\");\n}\n")
        (root / "clip.mov").write_bytes(b"\0" * 64)
        halves((640, 400), BLUE, RED).save(root / "other.png")
        outside = box.scratch / "outside.png"
        halves((64, 64), RED, RED).save(outside)
        proof.board = rpc(endpoint, "board.open", root=str(root))["board"]
        tiles = image_grid(proof)
        if baseline:
            with launch("m14-baseline", binary=baseline):
                proof.home()
                proof.shot("originals-before-m14")
                receipt["cases"]["latency_baseline"] = latency(proof, "baseline")
                receipt["cases"]["idle_baseline"] = idle(proof)
        with launch("m14-originals"):
            proof.home()
            proof.shot("originals", originals(proof, tiles))
            receipt["cases"]["latency_images"] = latency(proof, "images")
            proof.home()
            receipt["cases"]["idle_images"] = idle(proof)
            proof.evidence("drops", **prove_drops(proof, root, outside))
            proof.home()
            prove_picker(proof, tiles)

        # Twelve 24 MP files decode while the keys pan the board.
        heavy = box.scratch / "heavy"
        heavy.mkdir()
        proof.board = rpc(endpoint, "board.open", root=str(heavy))["board"]
        for i in range(12):
            halves((6000, 4000), RED, BLUE).save(heavy / f"{i}.png", pnginfo=None, compress_level=1)
            proof.create("image", (230 * (i % 4), 190 * (i // 4), 210, 170), path=f"{i}.png")
        with box.child("m14-heavy", viewer, "--socket", endpoint, "--board", proof.board, "--no-recent", env=env) as (proc, proof.log):
            proof.window = Window(box, display, proc)
            until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            receipt["cases"]["latency_while_decoding"] = latency(proof, "decoding 24 MP images")
            proof.home()
            proof.shot("heavy-decoded", lambda im: dict(tiles=[require(near(im.getpixel(tuple(map(round, (
                x + w / 4, y + 60)))), RED), f"tile {id} is not decoded") for id in proof.initial
                for x, y, w, _ in (proof.rect(id),)]))
            proof.window.quit()

        cwd = box.cwd
        cwd_shots = cwd / "shots"
        cwd_shots.mkdir()
        for path in shots.iterdir():
            (cwd_shots / path.name).write_bytes(path.read_bytes())
        proof.board = board
        terminal = proof.create("terminal", (0, 0, 620, 300), title="Agent")
        with launch("m14-terminal"):
            proof.home()
            proof.evidence("terminal_images", **prove_terminal(proof, terminal, box.home, cwd, cwd_shots / "screenshot.png"))
            proof.shot("terminal-images-pasted")
            proof.evidence("terminal_link", **prove_link(proof, terminal))

        # The same host behind SSH: the viewer has no path of its own to these files or this terminal.
        remote, calls = box.scratch / "remote", box.scratch / "ssh-calls"
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin = box.scratch / "ssh-bin"
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        ssh_env = dict(env, PATH=f"{ssh_bin}{os.pathsep}{env['PATH']}")
        for path in (*staged(box.home), cwd / "pasted.png", cwd / "dropped.jpg"):
            path.unlink()
        with launch("m14-ssh-terminal", "--ssh", TARGET, env=ssh_env):
            proof.home()
            evidence = prove_terminal(proof, terminal, box.home, cwd, cwd_shots / "screenshot.png")
            proof.evidence("ssh_terminal_images", **evidence)
            require("easl-paste-" in calls.read_text(), "the pasted images were not copied over ssh")
            proof.shot("ssh-terminal-images-pasted")
            proof.press("ctrl+shift+Escape")
        proof.board = rpc(endpoint, "board.open", root=str(root))["board"]
        with launch("m14-ssh-originals", "--ssh", TARGET, env=ssh_env):
            proof.home()
            proof.shot("ssh-originals", originals(proof, tiles))
            require("head -c 4194305" in calls.read_text(), "the original images were not read over ssh")
            before = proof.objects()
            drag(proof, (60, 420), root / "other.png")
            proof.shot("ssh-drop-refused",
                       lambda im: m11.reading(im, m13.footer(proof.window), "Can't drop files on a remote board."))
            require(proof.objects().keys() == before.keys(), "a local file made a tile on a remote board")
        slow = {name: case for name, case in receipt["cases"].items()
                if name.startswith("latency") and name != "latency_baseline" and case["main_thread_ran_max_ms"] >= STALL_MS}
        require(not slow, f"the main thread was busy for {STALL_MS} ms or more: {slow}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--baseline", type=Path, help="an earlier viewer to capture and time on the same image board")
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent", "baseline"):
        path = getattr(args, name)
        if path and not path.is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True), baseline=args.baseline),
               "M14 behavior on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
