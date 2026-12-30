#!/usr/bin/env python3
"""Prove where a browser tile's page is drawn: a page that an agent opens is drawn by the app that its user is in, and
goes on from there on another machine and back, by the tile's menu, by Undo, and by Draw Here where the other machine is
away or does not answer. On private X11, easld and zmx, with a second app on a machine called studio; requires bun and
Chrome. Record PNGs and receipt.json."""

import argparse
from contextlib import ExitStack
import ctypes
import http.server
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
from urllib.parse import urlparse

sys.dont_write_bytecode = True

from prove_browser_host_x11 import PAGES, Browsing, Site, quiet_enough
from prove_host_ports_x11 import ask
from prove_install_x11 import loopback
from prove_m10_x11 import center, text_lines
from prove_x11 import (
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, sha256, software_display, until,
)

FAR = "studio"
PAGES["/plan"] = "<!doctype html><title>Plan</title><h1>Plan</h1><select id=size><option>Small<option>Large</select>"


def on_studio():
    """Runs in the second app's process before the app does, which still has the proof's rights in its namespaces."""
    libc = ctypes.CDLL(None, use_errno=True)
    # CLONE_NEWUTS, from <sched.h>.
    if libc.unshare(0x04000000) or libc.sethostname(FAR.encode(), len(FAR)):
        raise OSError(ctypes.get_errno(), "no hostname of its own")


class Moving(Browsing):
    def drawer(self, tile):
        return self.object(tile)["props"].get("drawingMachine", {}).get("id")

    def drawn_by(self, tile, machine, path=None):
        def check():
            props = self.object(tile)["props"]
            require(props["drawingMachine"]["id"] == machine, f"the tile names {props['drawingMachine']}")
            require(path is None or urlparse(props["url"]).path == path, f"the page is at {props['url']}")
        self.wait(f"{tile} drawn by {machine}", check, 20)

    def bar(self, tile):
        """The middle of the tile's title bar, and where the bar is. It says what it says while the pointer is elsewhere."""
        self.window.xdo("mousemove", "--window", self.window.id, 100, 600)
        view, at = self.call("view.get", board=self.board)["viewport"], self.object(tile)["frame"]
        zoom = view["zoom"]
        x, y = (at["x"] - view["rect"]["x"]) * zoom, (at["y"] - view["rect"]["y"]) * zoom
        bounds = tuple(map(round, (x + 2, y + 1, x + at["w"] * zoom - 2, y + TILE_HEADER * zoom)))
        return center(bounds), bounds

    def canvas(self):
        """The window without its footer, beside which OCR can miss a tile's notice."""
        return 0, 0, self.window.width, self.window.canvas_height

    def reads(self, what, *wanted, crop=None):
        """Waits until the window, or its part `crop`, says all of `wanted`; returns where each line is."""
        def check():
            shown = text_lines(self.window.capture(), crop or (0, 0, self.window.width, self.window.height))
            # So it reads a small capital D.
            lines = {line.replace("Oraw", "Draw"): at for line, at in shown}
            missing = [text for text in wanted if not any(text in line for line in lines)]
            require(not missing, f"{missing} not in {list(lines)}")
            return lines
        return self.wait(what, check, 25)

    def emptied(self, tile, field):
        """Waits until the window shows the page of which `field` is empty: the picture of the one before stays until then."""
        x, y = self.spot(tile, field)
        zoom = self.call("view.get", board=self.board)["viewport"]["zoom"]
        size = self.eval(tile, f"(({{offsetWidth, offsetHeight}}) => [offsetWidth, offsetHeight])(document.querySelector('{field}'))")
        w, h = (side * zoom / 2 for side in size)
        inside = tuple(map(round, (x - w + 3, y - h + 3, x, y + h - 3)))
        self.wait(f"an empty {field}", lambda: require(
            self.window.capture().crop(inside).convert("L").getextrema()[0] > 150, "the window shows the page before"), 20)

    def menu(self, tile, machine, shot=None, rows=()):
        """Chooses `machine` under Draws On in the tile's menu, by the keys once it is open."""
        (x, y), _ = self.bar(tile)
        self.window.xdo("mousemove", "--window", self.window.id, x, y, "click", 3)
        self.reads("the tile's menu", "Draws On")
        self.type("draws")
        self.key("Right")
        self.reads("the machines", *rows, machine)
        if shot:
            self.shot(shot)
        self.type(machine.split()[0].lower())
        self.key("Return")

    def asks(self, tile, machine, about):
        """The menu asks before it moves the page to `machine`, and a no keeps the page."""
        drawer = self.drawer(tile)
        self.menu(tile, machine)
        self.reads("the question", "Move this page to", about)
        self.key("Escape")
        quiet_enough(self)
        require(self.drawer(tile) == drawer, "the page moved after a no")

    def press_help(self, label):
        """Presses the button of a tile's notice."""
        lines = self.reads(f"the button {label}", label, crop=self.canvas())
        left, top, right, bottom = next(bounds for line, bounds in lines.items() if label in line)
        # Buttons beside each other read as one line.
        line = next(line for line in lines if label in line)
        start = left + (right - left) * line.index(label) / len(line)
        end = left + (right - left) * (line.index(label) + len(label)) / len(line)
        self.window.xdo("mousemove", "--window", self.window.id, round((start + end) / 2), round((top + bottom) / 2), "click", 1)


def journey(box, viewer, easld, receipt, save, *, zmx, bun):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR", "EASL_BROWSER"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE", "DATA"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    loopback()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    site = f"http://127.0.0.1:{server.server_port}/"
    config, far_config = box.home / "desktop-config", box.home / "far-config"
    for directory in (config, far_config):
        directory.mkdir()
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        display, env = software_display(box, stack)
        env = dict(env, PATH=os.pathsep.join((str(zmx.parent), env["PATH"])), ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        env.pop("DBUS_SESSION_BUS_ADDRESS", None)
        # A display's cookie is kept under the name of the machine that asks for it.
        cookie = box.run("xauth", "-q", "-f", env["XAUTHORITY"], "list", env=env).stdout.split()[-1].decode()
        far = dict(env, EASL_DESKTOP_CONFIG_DIR=str(far_config), XAUTHORITY=str(box.scratch / "far.auth"),
                   **{f"XDG_{key}_HOME": str(box.home / f"far-{key.lower()}") for key in ("CACHE", "STATE", "DATA")})
        subprocess.run(["xauth", "-q", "-f", far["XAUTHORITY"], "add", env["DISPLAY"], ".", cookie], check=True, env=far,
                       preexec_fn=on_studio)

        proof = Moving(box, endpoint, board, bun, receipt, save)
        proof.agent_shell()
        link = ("--socket", endpoint, "--board", board, "--no-recent")

        def machine(name, there=True):
            def check():
                found = [client["identity"] for client in proof.clients() if (client["host"] == FAR) == (name == FAR)]
                require(len(found) == there, f"{name}: {proof.clients()}")
                return found
            return until(f"{name} attached: {there}", proof.near, check, 20)

        def app(name, environment, **options):
            process, log = stack.enter_context(box.child(name, viewer, *link, env=environment, **options))
            until(f"{name} ready", process, lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
            return process

        proof.near = app("studio-app", far, preexec_fn=on_studio)
        studio, = machine(FAR)
        guest, proof.near = proof.near, app("viewer", env)
        here, = machine("here")
        proof.window = Window(box, display, proof.near)
        proof.window.xdo("windowraise", proof.window.id, "windowfocus", "--sync", proof.window.id)
        proof.wait("the host knows where the user is", lambda: require(
            [client.get("focused") for client in proof.clients() if client["identity"] == here] == [board], f"{proof.clients()}"))

        proof.as_agent()

        # An agent opens a page. The studio's app attached first, and its user is not there.
        tile = proof.call("view.open_url", board=board, url=site)["object"]["id"]
        proof.drawn_by(tile, here, "/")
        proof.browse("wait", tile, "--load_state", "complete")
        proof.key("ctrl+9")
        quiet_enough(proof)
        proof.passed("opened_where_the_user_is", first_attached=FAR)

        # Away and back by the menu, from the address where the page is.
        proof.browse("navigate", tile, "--url", f"{site}plan")
        proof.browse("wait", tile, "--url_contains", "/plan")
        proof.menu(tile, FAR, "menu-here", ("This Computer",))
        proof.drawn_by(tile, studio, "/plan")
        _, title = proof.bar(tile)
        proof.reads("the title names the machine", f"on {FAR}", crop=title)
        proof.wait("the plan on the studio", lambda: require(proof.eval(tile, "document.title") == "Plan", "not there"), 20)
        proof.eval(tile, "document.querySelector('#size').selectedIndex = 1")
        proof.asks(tile, "This Computer", "What is filled in will be lost.")

        # A window that nobody opened by hand here.
        proof.browse("navigate", tile, "--url", site)
        proof.wait("the page with a sign-in", lambda: require(proof.eval(tile, "document.title") == "Orders", "not there"), 20)
        proof.browse("click", tile, "--selector", "#sign")
        popup, = proof.wait("the sign-in window", lambda: (
            others := proof.browsers().keys() - {tile}, require(len(others) == 1, f"{others}"))[0], 20)
        proof.key("ctrl+9")
        quiet_enough(proof)
        proof.asks(tile, "This Computer", "The sign-in in its other window will be lost.")
        proof.browse("click", popup, "--selector", "#ok")
        proof.wait("the sign-in is done", lambda: require(proof.browsers().keys() == {tile}, "its window is there"), 20)
        proof.key("ctrl+9")
        quiet_enough(proof)

        # The address of a page that did not load may hold a sign-in code.
        proof.browse("navigate", tile, "--url", "http://127.0.0.1:9/callback?code=secret")
        where = dict(id=tile, board=board, method="browser.url.get", params={})
        proof.wait("the studio's page does not load", lambda: require(
            not (now := ask(endpoint, "browser.call", where))["loaded"] and "secret" not in now["url"], f"{now}"), 20)
        proof.menu(tile, "This Computer")
        proof.drawn_by(tile, here, "/")
        require("secret" not in json.dumps(proof.call("board.get", board=board)), "the code is on the board")
        proof.menu(tile, FAR)
        proof.drawn_by(tile, studio, "/")
        proof.wait("the page is back at its form", lambda: require(proof.eval(tile, "document.title") == "Orders", "not there"), 20)
        proof.emptied(tile, "#name")
        quiet_enough(proof)
        proof.shot("drawn-elsewhere")
        proof.press(tile, "#name")
        proof.type("Ada")
        proof.wait("typed on the studio's page", lambda: require(
            (now := proof.eval(tile, "document.querySelector('#name').value")) == "Ada", now))
        proof.leave()
        proof.menu(tile, "This Computer", "menu-elsewhere", (FAR,))
        proof.reads("the question", "Move this page to this computer?", "What is filled in will be lost.")
        proof.shot("question")
        proof.key("Escape")
        quiet_enough(proof)
        require(proof.drawer(tile) == studio, "the page moved after a no")
        proof.menu(tile, "This Computer")
        proof.reads("the question again", "Move this page to this computer?")
        proof.key("Tab", "Return")
        proof.drawn_by(tile, here, "/")

        # The page takes a click and keys with the other machine gone.
        box.stop(guest)
        machine(FAR, there=False)
        proof.wait("the page loaded here", lambda: require(proof.eval(tile, "document.title") == "Orders", "not there"), 20)
        proof.emptied(tile, "#name")
        proof.press(tile, "#name")
        proof.type("typed here")
        proof.wait("a click and keys here", lambda: require(
            (now := proof.eval(tile, "[document.querySelector('#name').value, presses.textContent]")) == ["typed here", "0"], now))
        _, title = proof.bar(tile)
        require(not any(FAR in line for line, _ in text_lines(proof.window.capture(), title)), "the title still names the studio")
        proof.shot("drawn-here")
        proof.passed("moved_by_the_menu", asks_for_a_filled_form=True, asks_for_a_window=True, keeps_a_code_to_itself=True,
                     click_and_keys_with_the_other_machine_gone=True)

        # Undo puts it back, and Draw Here takes it from a machine that is away.
        proof.leave()
        proof.key("ctrl+z")
        proof.drawn_by(tile, studio, "/")
        proof.reads("the machine is away", f"{FAR} offline", "Retry", "Draw Here", crop=proof.canvas())
        proof.shot("offline")
        proof.press_help("Draw Here")
        proof.drawn_by(tile, here, "/")
        proof.wait("the page shows here again", lambda: require(proof.eval(tile, "document.title") == "Orders", "not there"), 20)
        proof.passed("undo_and_draw_here_offline")

        # A machine that is attached and does not answer.
        again = app("studio-again", far, preexec_fn=on_studio)
        require(machine(FAR) == [studio], "the studio came back as another machine")
        proof.window.xdo("windowraise", proof.window.id, "windowfocus", "--sync", proof.window.id)
        again.send_signal(signal.SIGSTOP)
        try:
            proof.menu(tile, FAR)
            proof.drawn_by(tile, studio, "/")
            proof.reads("no answer", f"{FAR} does not answer", "Retry", "Draw Here", crop=proof.canvas())
            proof.shot("no-answer")
            proof.press_help("Draw Here")
            proof.drawn_by(tile, here, "/")
            proof.wait("the page shows without its answer", lambda: require(
                proof.eval(tile, "document.title") == "Orders", "not there"), 20)
        finally:
            again.send_signal(signal.SIGCONT)
        proof.passed("draw_here_without_an_answer")
        proof.window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--bun", type=Path, default=shutil.which("bun"), help="runs the easl CLI")
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent", "bun"):
        path = getattr(args, name)
        if path is None or not path.is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True), bun=args.bun.resolve(strict=True)),
               "Where a browser tile is drawn", dict(ok=False, frames=[], cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
