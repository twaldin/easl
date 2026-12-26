#!/usr/bin/env python3
"""Prove Go to Definition, Find References and Outline on private X11 and easld: with rust-analyzer, over SSH, and
by text when a server is missing or silent. Record PNGs, idle damage, input latency and receipt.json."""

import argparse
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import time

from PIL import Image

sys.dont_write_bytecode = True

import prove_m10_x11 as m10
import prove_m11_x11 as m11
import prove_m12_x11 as m12
import prove_m13_x11 as m13
import prove_m14_x11 as m14
from prove_x11 import (config_dir, 
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, record, require, rpc, scrimmed, sha256, software_display, until,
)

ROW, GUTTER, COLUMN = 16, 48, 6.62
FILLER = "".join(f"\nfn step_{n}(value: u32) -> u32 {{\n    value + {n}\n}}\n" for n in range(24))
MAIN = """mod shape;

use shape::Shape;

fn main() {
    let shape = Shape { side: 4 };
    let crab = "🦀🦀"; let total = shape.area();
    describe(&shape, crab, total);
}
""" + FILLER + """
fn describe(shape: &Shape, crab: &str, total: u32) {
    let again = shape.area();
    assert_eq!(again, total, "{crab}");
}
"""
SHAPE = """//! Shapes of the proof.

pub struct Shape {
    pub side: u32,
}

impl Shape {
    pub fn area(&self) -> u32 {
        self.side * self.side
    }

    pub fn perimeter(&self) -> u32 {
        self.side * 4
    }
}

pub trait Named {
    fn name(&self) -> String;
}

impl Named for Shape {
    fn name(&self) -> String {
        String::from("square")
    }
}
"""
LOADER = "local M = {}\n\nfunction load_all(names)\n  return names\nend\n\nfunction load_one(names)\n  return names[1]\nend\n"
SCRIPT = "local names = {}\n\nprint(load_all(names))\n\n-- load_all_more is another name\n"
# Its second line has room in a tile of 420 for all but its last call.
CALL = f'print("{"a" * 40}", load_one(names))'
WIDE = f"-- first\n{CALL}\n-- third\n" + "".join(f"-- line {n}\n" for n in range(4, 60))
GO = "package main\n\nfunc main() {\n\tgreet()\n}\n"
GREET = "package main\n\nfunc greet() {\n}\n"


def write_crate(root, box):
    (root / "src").mkdir(parents=True)
    (root / "go").mkdir()
    for path, text in {
        "Cargo.toml": '[package]\nname = "proof"\nversion = "0.1.0"\nedition = "2021"\n',
        "Cargo.lock": 'version = 3\n\n[[package]]\nname = "proof"\nversion = "0.1.0"\n',
        "src/main.rs": MAIN, "src/shape.rs": SHAPE, "loader.lua": LOADER, "script.lua": SCRIPT, "wide.lua": WIDE,
        "go/go.mod": "module proof\n", "go/main.go": GO, "go/greet.go": GREET,
    }.items():
        (root / path).write_text(text, encoding="utf-8")

    def git(*args):
        return subprocess.run(("git", "-c", "user.name=Proof", "-c", "user.email=proof@example.com", *args), cwd=root,
                              env=box.env, check=True, capture_output=True, text=True, timeout=10).stdout.strip()

    git("init", "-q")
    git("add", ".")
    git("commit", "-qm", "Start")
    return git("rev-parse", "HEAD")


def line_of(text, start):
    return next(n for n, line in enumerate(text.splitlines(), 1) if line.startswith(start))


def servers(root):
    """The language servers that work in the proof's crate, by PID."""
    found = {}
    for process in Path("/proc").iterdir():
        if process.name.isdecimal():
            try:
                if (process / "cwd").readlink().is_relative_to(root):
                    found[int(process.name)] = (process / "cmdline").read_bytes().split(b"\0")[0].decode()
            except OSError:
                continue
    return found


class Replay(m12.Replay):
    def text_point(self, tile, row, column, header=0):
        x, y, _, _ = self.rect(tile)
        return x + 1 + GUTTER + (column + .5) * COLUMN, y + 31 + (row + header + .5) * ROW

    def ctrl_click(self, point, *more):
        keys = ("ctrl", *more)
        self.window.xdo("mousemove", "--window", self.window.id, *map(round, point),
                        *(part for key in keys for part in ("keydown", key)), "click", 1,
                        *(part for key in keys for part in ("keyup", key)))

    def code(self, *phrases):
        """The first row of the selected tile's text, which holds `phrases`."""
        image = self.window.capture()
        left, top, right, bottom = map(round, self.selected(image)["bounds"])
        lines = read(image, (left + 2, top + TILE_HEADER + 1, right - 2, bottom - 2))
        text = m11.normalized(" ".join(text for text, _ in lines))
        for phrase in phrases:
            require(m11.normalized(phrase) in text, f"{phrase!r} is not among {lines}")
        return dict(first=lines[0][0])

    def notice(self, label, text):
        return self.shot(label, lambda im: m11.reading(im, m13.footer(self.window), text))

    def footer(self, text):
        self.wait(f"footer says {text!r}", lambda: m11.reading(self.window.capture(), m13.footer(self.window), text))

    def listing(self, label, *phrases, absent=()):
        def check(im):
            require(scrimmed(self.window, im), "the list is closed")
            lines = read(listed(im), (280, 57, 920, 640))
            text = m11.normalized(" ".join(text for text, _ in lines))
            for phrase in phrases:
                require(m11.normalized(phrase) in text, f"{phrase!r} is not among {lines}")
            for phrase in absent:
                require(m11.normalized(phrase) not in text, f"{phrase!r} is among {lines}")
            return dict(lines=[text for text, _ in lines])
        return self.shot(label, check)

    def closed(self):
        self.wait("the list closes", lambda: require(not scrimmed(self.window, self.window.capture()), "still open"))


def read(image, crop):
    try:
        return list(m10.text_lines(image, crop))
    except subprocess.TimeoutExpired:
        raise AssertionError("the text took too long to read") from None


def listed(image):
    """The list's text alone: the outline of a row beside its text spoils the reading of both."""
    panel = image.getpixel((286, 70))
    bottom = next(y for y in range(70, image.height) if image.getpixel((286, y)) != panel)
    image = image.convert("L").point(lambda level: 0 if level < 90 else level)
    text = Image.new("L", image.size)
    for box in ((290, 66, 910, 98), (298, 106, 902, 132), *((298, y, 902, y + 22) for y in range(150, bottom - 24, 34))):
        text.paste(image.crop(box), box)
    return text


def opened(proof, before, path, line):
    tile, = m14.new_objects(proof, before, 1)
    require(tile["type"] == "code" and tile["props"]["path"].endswith(path)
            and tile["props"]["range"] == dict(start=line, end=line), f"opened {tile}")
    proof.initial[tile["id"]] = tile
    return tile["id"]


def frame_of(proof, tile):
    """`tile` as the pointer finds it: Back must return the camera there."""
    return proof.wait("selected tile", lambda: proof.selected(proof.window.capture()))["bounds"]


def prove_rust(proof, root, main, area):
    win = proof.window
    require(not servers(root), f"a server ran before anything was asked: {servers(root)}")
    proof.home()
    proof.click_tile(main, header=True)
    proof.quiet()
    before, home = proof.objects(), frame_of(proof, main)
    x, y, w, h = proof.rect(main)
    # The column follows two emoji: UTF-16 places it two units after its character.
    word = proof.wait("shape.area", lambda: m11.words(win.capture(), (x + 2, y + 27, x + w - 2, y + h - 2), "shape.area"))
    began = time.monotonic()
    proof.ctrl_click((word[2] - 34, (word[1] + word[3]) / 2))
    shape = proof.wait("definition opens", lambda: opened(proof, before, "src/shape.rs", area))
    seconds = round(time.monotonic() - began, 2)
    running = servers(root)
    require(any(name.endswith("rust-analyzer") for name in running.values()), f"no rust-analyzer among {running}")
    proof.quiet()
    proof.shot("definition-by-click", lambda im: proof.code("pub fn area(&self)"))
    proof.press("ctrl+bracketleft")
    proof.quiet()
    require(frame_of(proof, main) == home, "Back did not return to the code it left")
    proof.evidence("definition_by_click", seconds=seconds, servers=sorted(Path(name).name for name in running.values()))
    return shape, running


def prove_same_tile(proof, main, describe):
    """A definition in the file the tile shows scrolls it, and Back scrolls it back."""
    top = proof.code()["first"]
    before = proof.objects()
    proof.ctrl_click(proof.text_point(main, 7, 6))
    proof.wait("the tile scrolls to describe", lambda: proof.code("fn describe(shape"))
    proof.press("ctrl+bracketleft")
    proof.wait("Back scrolls to where it was", lambda: require(proof.code()["first"] == top, "not there"))
    proof.press("ctrl+bracketright")
    proof.wait("Forward goes to describe again", lambda: proof.code("fn describe(shape"))
    proof.press("ctrl+super+r")
    proof.listing("references", "2 references to describe", "src/main.rs", str(describe), "describe(&shape, crab, total)")
    proof.press("Escape")
    proof.closed()
    require(proof.objects().keys() == before.keys(), "a jump within the tile made another")
    proof.press("ctrl+bracketleft")
    proof.wait("Back again", lambda: require(proof.code()["first"] == top, "not there"))


def prove_lists(proof, shape):
    proof.home()
    proof.click_tile(shape, header=True)
    proof.quiet()
    before = proof.objects()
    proof.press("ctrl+super+r")
    proof.listing("references-by-file", "3 references to area", "src/main.rs", "src/shape.rs", "pub fn area(&self)")
    proof.type("again")
    proof.listing("references-filtered", "let again = shape.area();", absent=("pub fn area",))
    proof.press("Return")
    proof.closed()
    proof.wait("the reference shows", lambda: proof.code("let again = shape.area()"))
    proof.press("ctrl+bracketleft")
    proof.quiet()
    proof.wait("Back selects the file it left", lambda: proof.code("pub fn area(&self)"))
    proof.press("ctrl+super+o")
    proof.listing("outline", "Outline", "Shape struct", "perimeter method", "Named trait", "impl Named for Shape", absent=("from syntax",))
    proof.type("peri")
    proof.listing("outline-filtered", "perimeter", absent=("Named",))
    proof.press("Return")
    proof.closed()
    proof.shot("outline-chosen", lambda im: proof.code("pub fn perimeter(&self)"))
    # From the mouse: the second row of the unfiltered outline.
    proof.press("ctrl+super+o")
    proof.listing("outline-again", "Named")
    proof.press("Down", "Up", "Escape")
    proof.closed()
    require(proof.objects().keys() == before.keys(), "a list changed the board")


def prove_shortcut(proof, call, describe):
    """A tile aimed at a line of its file: the shortcut means the first name there."""
    before = proof.objects()
    proof.click_tile(call, header=True)
    proof.quiet()
    proof.press("ctrl+super+j")
    proof.wait("the tile scrolls to describe", lambda: proof.code("fn describe(shape"))
    proof.shot("definition-by-shortcut", lambda im: proof.code("fn describe(shape"))
    require(proof.objects().keys() == before.keys(), "a definition in the same file made a tile")
    proof.press("ctrl+bracketleft")
    proof.wait("Back returns to the call", lambda: proof.code("describe(&shape, crab"))
    proof.press("ctrl+alt+super+j")
    proof.wait("definition in a new tile", lambda: opened(proof, before, "src/main.rs", describe))
    proof.quiet()
    proof.shot("definition-in-new-tile", lambda im: proof.code("fn describe(shape"))
    proof.press("Delete")
    proof.wait("the new tile goes", lambda: require(proof.objects().keys() == before.keys(), "still there"))
    proof.quiet()


def prove_wrapped(proof, wide):
    """A line longer than its tile goes on in a row below, where it scrolls, copies, and opens a definition as any row."""
    before = proof.objects()
    proof.home()
    proof.click_tile(wide, header=True)
    proof.quiet()
    proof.shot("wrapped-line")
    proof.set_clip("nothing copied")
    proof.drag_path([tuple(map(round, proof.text_point(wide, row, column - .4))) for row, column in ((1, 7), (2, 2), (2, 10))])
    proof.shot("wrapped-selection")
    proof.press("ctrl+c")
    proof.expect_text(CALL[7:CALL.index("(names")])
    proof.ctrl_click(proof.text_point(wide, 2, 5))
    loader = proof.wait("a name in the second row of its line opens its declaration", lambda: opened(proof, before, "loader.lua", 7))
    proof.quiet()
    proof.call("object.delete", id=loader)
    proof.home()
    proof.click_tile(wide, header=True)
    x, y, w, h = proof.rect(wide)
    proof.move((round(x + w / 2), round(y + h / 2)))
    proof.window.xdo("click", 5)
    proof.wait("one notch of the wheel goes on by three rows", lambda: require(
        "third" in m11.normalized(proof.code()["first"]), "the third line is not the first"))


def prove_text(proof, script, silent, pinned):
    before = proof.objects()
    proof.home()
    proof.click_tile(script, header=True)
    proof.quiet()
    proof.press("ctrl+super+r")
    proof.wait("a name to look for", lambda: require(scrimmed(proof.window, proof.window.capture()), "no list"))
    proof.press("Escape")
    proof.closed()
    proof.ctrl_click(proof.text_point(script, 2, 8))
    loader = proof.wait("text search opens the declaration", lambda: opened(proof, before, "loader.lua", 3))
    proof.notice("text-definition", "Found by text search.")
    proof.quiet()
    proof.press("ctrl+super+r")
    proof.listing("text-references", "2 matches for load_all", "text search", "script.lua", "print(load_all(names))",
                  absent=("load_all_more",))
    proof.press("Escape")
    proof.closed()
    proof.press("ctrl+bracketleft")
    proof.quiet()

    before = proof.objects()
    proof.click_tile(pinned, header=True)
    proof.press("ctrl+super+j")
    proof.notice("another-commit", "This code is from another commit.")
    require(proof.objects().keys() == before.keys(), "pinned code answered")

    proof.click_tile(silent, header=True)
    began = time.monotonic()
    proof.ctrl_click(proof.text_point(silent, 3, 6))
    proof.footer("Finding definition")
    until("a silent server's question falls back", proof.window.process,
          lambda: opened(proof, before, "go/greet.go", 3), timeout=14)
    seconds = time.monotonic() - began
    require(seconds < 13, f"the fallback took {seconds:.1f} s")
    proof.footer("Found by text search.")
    proof.evidence("silent_server", fallback_seconds=round(seconds, 1))


def gone(root, seconds):
    deadline = time.monotonic() + seconds
    while left := servers(root):
        require(time.monotonic() < deadline, f"still running: {left}")
        time.sleep(.05)


def journey(box, viewer, easld, receipt, save, *, toolchain):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    box.env.update(CARGO_HOME=str(box.scratch / "cargo"), SHELL="/bin/sh")
    os.environ.clear()
    os.environ.update(box.env)
    config, tools, root = box.home / "desktop-config", box.scratch / "tools", box.scratch / "crate"
    config_dir(config)
    tools.mkdir()
    (tools / "gopls").write_text("#!/bin/sh\nexec sleep 600\n")
    (tools / "gopls").chmod(0o755)
    commit = write_crate(root, box)
    area, describe = line_of(SHAPE, "    pub fn area"), line_of(MAIN, "fn describe")
    endpoint = box.scratch / "easld.sock"
    with box.daemon("easld", easld, endpoint), ExitStack() as stack:
        board = rpc(endpoint, "board.open", root=str(root))["board"]
        display, env = software_display(box, stack, screen=(1280, 880))
        path = os.pathsep.join((str(tools), str(toolchain / "bin"), env["PATH"]))
        env = dict(env, PATH=path, EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Replay(box, endpoint, board, None, receipt, save)

        @contextmanager
        def launch(name, *link, env=env):
            with box.child(name, viewer, *(link or ("--socket", endpoint)), "--board", board, "--no-recent",
                           env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                proof.resize_for_drawing()
                until("live board ready", proc,
                      lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                yield
                proof.window.quit()
                require(not servers(root), f"servers outlived the viewer: {servers(root)}")

        main = proof.create("code", (0, 0, 520, 300), path="src/main.rs")
        proof.initial = proof.objects()
        with launch("rust"):
            receipt["cases"]["latency_without_server"] = m14.latency(proof, "panning without a server", inputs=20)
            shape, _ = prove_rust(proof, root, main, area)
            prove_same_tile(proof, main, describe)
            prove_lists(proof, shape)
            receipt["cases"]["idle_with_server"] = m14.idle(proof)
            receipt["cases"]["latency_with_server"] = m14.latency(proof, "panning with a server", inputs=20)
            require(servers(root), "the server ended before its board closed")

        call = proof.create("code", (0, 330, 520, 200), path="src/main.rs", range=dict(start=8, end=8))
        proof.initial = proof.objects()
        with launch("close"):
            proof.home()
            prove_shortcut(proof, call, describe)
            require(servers(root), "no server")
            proof.call("board.close")
            gone(root, 5)
            proof.evidence("board_closed", servers_left=0, viewer_runs=proof.window.process.poll() is None)
        rpc(endpoint, "board.open", root=str(root))

        for tile in (shape, call):
            proof.call("object.delete", id=tile)
        remote, calls, ssh_bin = box.scratch / "remote", box.scratch / "ssh-calls", box.scratch / "ssh-bin"
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(m14.FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        proof.initial = proof.objects()
        with launch("ssh", "--ssh", m14.TARGET, env=dict(env, PATH=f"{ssh_bin}{os.pathsep}{path}")):
            shape, _ = prove_rust(proof, root, main, area)
            require("rust-analyzer" in calls.read_text(), "the server did not run over SSH")
        proof.call("object.delete", id=shape)

        script = proof.create("code", (540, 0, 420, 180), path="script.lua")
        silent = proof.create("code", (0, 320, 420, 180), path="go/main.go")
        pinned = proof.create("code", (540, 320, 420, 180), path="src/shape.rs", pinnedCommit=commit)
        wide = proof.create("code", (540, 190, 420, 120), path="wide.lua")
        proof.initial = proof.objects()
        with launch("text"):
            prove_wrapped(proof, wide)
            prove_text(proof, script, silent, pinned)
            require(any("sleep" in name for name in servers(root).values()), "the silent server is not running")
        slow = receipt["cases"]["latency_with_server"]
        require(slow["main_thread_ran_max_ms"] < m14.STALL_MS, f"an input held the main thread: {slow}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--toolchain", type=Path, help="the Rust toolchain that holds rust-analyzer",
                        default=Path.home() / ".rustup/toolchains/stable-x86_64-unknown-linux-gnu")
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False, html_video=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent", "toolchain"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, toolchain=args.toolchain.resolve(strict=True)),
               "Code navigation on private X11", dict(ok=False, frames={}, cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
