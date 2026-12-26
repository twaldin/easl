#!/usr/bin/env python3
"""Prove call graphs on private X11 and easld with rust-analyzer, here and over SSH: who calls a function, what a change
of the code does to the graph, the code that a node opens, a picture of it, and why a tile has none. Record PNGs and
receipt.json."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import shlex
import signal
import sys
import time

sys.dont_write_bytecode = True

import prove_code_nav_x11 as nav
import prove_m11_x11 as m11
import prove_m14_x11 as m14
from prove_x11 import (config_dir,
    SIGNALS, Window, interrupts, isolate, record, require, rpc, sha256, software_display, until,
)

# Two columns fill it at full size.
TILE = (0, 0, 780, 420)
DOUBLE = "\npub fn double(shape: &shape::Shape) -> u32 {\n    shape.area() * 2\n}\n"


class Replay(nav.Replay):
    def half(self, tile, right):
        """Where the callers of a graph are, or the function that they call."""
        x, y, w, h = self.rect(tile)
        return (x + w / 2 if right else x + 4, y + 56, x + w - 4 if right else x + w / 2 - 40, y + h - 4)

    def graph(self, label, tile, check):
        """The graph of `tile` on the host, once `check` finds it right. The server may still read its project."""
        def right():
            graph = self.objects()[tile]["props"].get("graph") or {}
            names = {node["name"].split("(")[0]: node for node in graph.get("nodes", [])}
            require(check(graph, names), f"{sorted(names)}, {graph.get('error')}")
            return graph
        return until(label, self.window.process, right, timeout=90, interval=.3)

    def shows(self, label, tile, *callers):
        """`tile` shows these words of the callers, and what they call to the right of them."""
        def check(image):
            for words in callers:
                m11.words(image, self.half(tile, False), words)
            m11.words(image, self.half(tile, True), "pub fn area")
            return dict(callers=callers)
        return self.shot(label, check)


def prove_graph(proof, root):
    """A graph from nothing, as the code changes, and to the code. Returns its tile."""
    main = root / "src/main.rs"
    code = main.read_text()
    line = nav.line_of(code, "fn main")
    first = f"main.rs:{line}"
    began = time.monotonic()
    tile = proof.create("diagram", TILE, symbol="Shape.area", path="src/shape.rs", direction="incoming", depth=1)
    graph = proof.graph("the callers of area", tile, lambda _, names: {"main", "describe", "area"} <= names.keys())
    seconds = round(time.monotonic() - began, 2)
    levels = {node["name"]: node["level"] for node in graph["nodes"]}
    require(levels == dict(main=-1, describe=-1, area=0), f"levels {levels}")
    proof.home()
    proof.shows("callers", tile, first, "describe")

    main.write_text(code + DOUBLE)
    proof.graph("a new caller", tile, lambda _, names: "double" in names)
    proof.quiet()
    proof.shows("caller-added", tile, first, "describe", "double")
    main.write_text(code)
    proof.graph("a caller that is gone", tile, lambda _, names: names.get("double", {}).get("stale"))
    proof.quiet()
    proof.shows("caller-gone", tile, first, "stale")

    before = proof.objects()
    left, top, right, bottom = m11.words(proof.window.capture(), proof.half(tile, False), first)
    at = round((left + right) / 2), round((top + bottom) / 2)
    proof.click(*at)
    proof.quiet()
    proof.window.xdo("mousemove", "--window", proof.window.id, *at, "click", "--repeat", 2, "--delay", 60, 1)
    nav.opened(proof, before, "src/main.rs", line)
    proof.evidence("graph", seconds=seconds, servers=sorted(Path(name).name for name in nav.servers(root).values()))
    return tile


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
    config, root = box.home / "desktop-config", box.scratch / "crate"
    config_dir(config)
    # The host asks an app that serves it for the graph.
    settings = config / "settings.json"
    settings.write_text(json.dumps(json.loads(settings.read_text()) | dict(serveAgents=True)))
    nav.write_crate(root, box)
    endpoint = box.scratch / "easld.sock"
    with box.daemon("easld", easld, endpoint), ExitStack() as stack:
        board = rpc(endpoint, "board.open", root=str(root))["board"]
        display, env = software_display(box, stack, screen=(1280, 880))
        without = [folder for folder in env["PATH"].split(os.pathsep) if not (Path(folder) / "rust-analyzer").exists()]
        bare = dict(env, PATH=os.pathsep.join(without), EASL_DESKTOP_CONFIG_DIR=str(config))
        path = os.pathsep.join((str(toolchain / "bin"), env["PATH"]))
        proof = Replay(box, endpoint, board, None, receipt, save)

        @contextmanager
        def launch(name, *link, env):
            with box.child(name, viewer, *(link or ("--socket", endpoint)), "--board", board, "--no-recent",
                           env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                proof.resize_for_drawing()
                until("live board ready", proc,
                      lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                yield
                proof.window.quit()
                require(not nav.servers(root), f"servers outlived the viewer: {nav.servers(root)}")

        def clear():
            for tile in proof.objects():
                proof.call("object.delete", id=tile)

        with launch("here", env=dict(bare, PATH=path)):
            tile = prove_graph(proof, root)
            shown, = proof.call("view.render", target=tile, timeoutMs=8000)["objects"]
            require(shown["state"] == "rendered", f"the picture has {shown}")
        clear()

        remote, calls, ssh_bin = box.scratch / "remote", box.scratch / "ssh-calls", box.scratch / "ssh-bin"
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(m14.FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        with launch("ssh", "--ssh", m14.TARGET, env=dict(bare, PATH=f"{ssh_bin}{os.pathsep}{path}")):
            prove_graph(proof, root)
            require("rust-analyzer" in calls.read_text(), "the server did not run over SSH")
        clear()

        with launch("bare", env=bare):
            tile = proof.create("diagram", TILE, symbol="Shape.area", path="src/shape.rs", direction="incoming", depth=1)
            proof.graph("no server", tile, lambda graph, names: "rust-analyzer" in (graph.get("error") or "") and not names)
            proof.home()
            x, y, w, h = proof.rect(tile)
            proof.shot("no-server", lambda im: m11.reading(im, (x + 4, y + 30, x + w - 4, y + h - 4), "No rust-analyzer on the PATH"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--toolchain", type=Path, help="the Rust toolchain that holds rust-analyzer",
                        default=Path.home() / ".rustup/toolchains/stable-x86_64-unknown-linux-gnu")
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent", "toolchain"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, toolchain=args.toolchain.resolve(strict=True)),
               "Call graphs on private X11", dict(ok=False, frames={}, cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
