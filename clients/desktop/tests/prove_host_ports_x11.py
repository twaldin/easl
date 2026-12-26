#!/usr/bin/env python3
"""Prove on private X11 that a browser tile of a board opened over SSH shows the web servers of the board's host. The host
is a network of its own, with its servers on its loopback and a real `sshd` that is reached through a socket. A page asks
for another port and for sockets, a server comes up late, the connection is lost, the host refuses to forward, and no
`ssh` is left once the tile is gone, the app quits, or the app is killed. Requires Chrome and sshd. Record PNGs and
receipt.json."""

import argparse
import base64
from contextlib import ExitStack, contextmanager, suppress
import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time

sys.dont_write_bytecode = True

from prove_install_x11 import loopback
from prove_x11 import (
    SIGNALS, Window, interrupts, isolate, quiet, record, require, rpc, seed, sha256, software_display, until,
)

TARGET = "devbox"
SSHD = shutil.which("sshd", path=os.pathsep.join((os.environ.get("PATH", os.defpath), "/usr/sbin", "/sbin")))
# The ports of the servers: a page, what it asks for, a socket of its own, one that comes up late, and one that the
# app's machine has as well.
SHOP, API, LIVE, LATE, BOTH, BARRED = 3000, 8080, 4000, 5173, 5000, 6100
# How long a port stays after the last tile that needed it.
GRACE_S = 60
PAGE = f"""<!doctype html><title>Shop</title>
<body style="font:18px sans-serif;margin:32px;background:#fff;color:#111"><h1>Orders of today</h1>
<p>From the API: <b id=api>waits</b></p><p>This server's socket: <b id=own>waits</b></p>
<p>Another server's socket: <b id=other>waits</b></p>
<script>
const ask = () => fetch('http://localhost:{API}/orders').then(got => got.text())
ask().then(text => {{ api.textContent = text }}, error => {{ api.textContent = error }})
const listen = (port, into) => {{
  const socket = new WebSocket(`ws://localhost:${{port}}/live`)
  socket.onmessage = event => {{ into.textContent = event.data }}
  socket.onclose = () => {{ into.textContent = 'closed'; setTimeout(listen, 500, port, into) }}
}}
listen({SHOP}, own); listen({LIVE}, other)
</script>"""


class Server(http.server.BaseHTTPRequestHandler):
    """A page, an answer, or a socket that says one thing."""
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        if key := self.headers.get("Sec-WebSocket-Key"):
            accept = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
            self.send_response(101)
            for name, value in (("Upgrade", "websocket"), ("Connection", "Upgrade"),
                                ("Sec-WebSocket-Accept", base64.b64encode(accept).decode())):
                self.send_header(name, value)
            self.end_headers()
            said = f"open on {self.server.server_port}".encode()
            self.wfile.write(bytes((0x81, len(said))) + said)
            self.close_connection = True
            self.connection.recv(1)
            return
        port = self.server.server_port
        body = (PAGE if port == SHOP else "7 orders" if port == API else
                f"<!doctype html><title>{self.server.name} {port}</title><h1>{self.server.name} {port}</h1>").encode()
        self.send_response(200)
        for name, value in (("Content-Type", "text/html; charset=utf-8"), ("Access-Control-Allow-Origin", "*"),
                            ("Cache-Control", "no-store"), ("Content-Length", str(len(body)))):
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def serve(name, port):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Server)
    server.name = name
    threading.Thread(target=server.serve_forever, daemon=True).start()


def host(keys):
    """The board's host: a network of its own, whose `sshd` answers whoever connects to the socket `door`."""
    isolate()
    loopback()
    for port in (SHOP, API, LIVE, BOTH, BARRED):
        serve("Host", port)

    def late():
        while not (keys / "late").exists():
            time.sleep(.05)
        serve("Host", LATE)

    threading.Thread(target=late, daemon=True).start()
    with socket.socket(socket.AF_UNIX) as door:
        door.bind(str(keys / "door"))
        door.listen(64)
        while True:
            guest, _ = door.accept()
            with guest:
                subprocess.Popen((SSHD, "-i", "-e", "-f", str(keys / "sshd_config")), stdin=guest, stdout=guest)


if sys.argv[1:2] == ["--host"]:
    host(Path(sys.argv[2]))
    sys.exit()


@contextmanager
def far_host(box):
    """Runs the host, and gives its home, the directory of an `ssh` that knows no other, and what sets its `sshd`."""
    far, path, keys = box.scratch / "sshd-remote", box.scratch / "sshd-bin", box.scratch / "sshd-keys"
    for directory in (far, path, keys):
        directory.mkdir(mode=0o700)
    for name in ("host", "user"):
        made = box.run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(keys / name))
        require(made.returncode == 0, f"ssh-keygen: {made.stderr.decode(errors='replace')}")
    options = lambda pairs: "".join(f"{name} {value}\n" for name, value in pairs.items())

    def allow(forwarding):
        """Counts for the connections from now on."""
        (keys / "next").write_text(options({
            "HostKey": keys / "host", "AuthorizedKeysFile": keys / "user.pub", "PidFile": "none", "UsePAM": "no",
            "StrictModes": "no", "PasswordAuthentication": "no", "KbdInteractiveAuthentication": "no",
            "PermitUserRC": "no", "SetEnv": f"HOME={far}", "AllowTcpForwarding": "yes" if forwarding else "no"}))
        (keys / "next").replace(keys / "sshd_config")

    allow(True)
    (keys / "known").write_text(f"{TARGET} {(keys / 'host.pub').read_text()}")
    (keys / "ssh_config").write_text(options({
        "ProxyCommand": f"nc -U {keys / 'door'}", "IdentityFile": keys / "user", "IdentitiesOnly": "yes",
        "IdentityAgent": "none", "UserKnownHostsFile": keys / "known", "GlobalKnownHostsFile": "/dev/null",
        "StrictHostKeyChecking": "yes"}))
    (path / "ssh").write_text(f'#!/bin/sh\nexec /usr/bin/ssh -F {keys}/ssh_config "$@"\n')
    (path / "ssh").chmod(0o700)
    with box.child("host", sys.executable, Path(__file__).resolve(), "--host", keys) as (process, _):
        def answers():
            home = box.run(str(path / "ssh"), TARGET, 'printf %s "$HOME"')
            # Anything else would lead the viewer to the user's own board.
            require(home.stdout == os.fsencode(far), f"sshd: {home.stdout} {home.stderr.decode(errors='replace')}")

        until("sshd answers", process, answers, 20)
        yield far, path, keys, allow


def connections():
    """The arguments of every `ssh` to the host that is there, by process."""
    found = {}
    for entry in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            words = entry.read_text().split("\0")
        except OSError:
            continue
        if words[0].endswith("ssh") and any(word.endswith("sshd-keys/ssh_config") for word in words):
            found[int(entry.parent.name)] = words
    return found


def forwards():
    """The ports of this machine that lead to the host, by the `ssh` of each."""
    return {process: int(words[words.index("-L") + 1].split(":")[1]) for process, words in connections().items() if "-L" in words}


def ask(endpoint, asked, params):
    """What only the app can answer, which may take it a while."""
    with socket.socket(socket.AF_UNIX) as client, client.makefile("rwb") as wire:
        client.settimeout(30)
        client.connect(str(endpoint))
        wire.write(json.dumps(dict(id="1", method=asked, params=params)).encode() + b"\n")
        wire.flush()
        reply = json.loads(wire.readline())
    require(reply["ok"], f"{asked}: {reply.get('error')}")
    return reply["result"]


def evaluate(endpoint, tile, script):
    return ask(endpoint, "browser.call", dict(id=tile, method="browser.eval", params=dict(script=script)))["value"]


class Proof:
    def __init__(self, box, endpoint, board, receipt, save):
        self.box, self.endpoint, self.board, self.receipt, self.save = box, endpoint, board, receipt, save

    def passed(self, name, **evidence):
        self.receipt["cases"][name] = evidence
        self.save()

    def call(self, method, **params):
        return rpc(self.endpoint, method, **params)

    def wait(self, label, probe, timeout=20):
        try:
            return until(label, self.window.process, probe, timeout)
        except AssertionError:
            if self.window.process.poll() is None:
                self.window.capture().save(self.box.out / "failed.png")
            raise

    def shot(self, name):
        quiet(self.window.process)
        self.window.capture().save(self.box.out / f"{name}.png")
        self.receipt["frames"].append(f"{name}.png")

    @contextmanager
    def viewer(self, name, viewer, display, env):
        with self.box.child(name, viewer, "--ssh", TARGET, "--board", self.board, "--no-recent", env=env) as (process, log):
            self.window = Window(self.box, display, process)
            until("live board ready", process, lambda: require("board.get loaded " in log.read_text(), "board not loaded"), 20)

            def attached():
                clients = [client for client in self.call("client.list")["clients"] if "browser.call" in client["serves"]]
                require(len(clients) == 1, f"attached: {clients}")
                return clients[0]["identity"]

            self.identity = self.wait("the viewer draws pages", attached)
            yield process

    def tile(self, url, frame):
        return self.call("object.create", board=self.board, type="browser", overlap="allow", frame=dict(zip("xywh", frame)),
                         props=dict(url=url, drawingMachine=dict(id=self.identity, host="here")))["object"]["id"]

    def page(self, tile, script):
        """What `script` gives in the page of `tile`."""
        return evaluate(self.endpoint, tile, script)

    def reads(self, tile, script, wanted, timeout=20):
        return self.wait(f"{script} is {wanted!r}", lambda: require(
            (now := self.page(tile, script)) == wanted, f"it is {now!r}"), timeout)

    def ends(self, label, ended, limit):
        """How long it took until nothing of `ended` is left."""
        started = time.monotonic()
        while left := ended():
            require(time.monotonic() < started + limit, f"{label}: {left} left")
            time.sleep(.05)
        return round(time.monotonic() - started, 1)


SAID = "[api, own, other].map(part => part.textContent)"
ALL = ["7 orders", f"open on {SHOP}", f"open on {LIVE}"]


def journey(box, viewer, easld, receipt, save):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld))}
    for key in ("PATH", "LD_LIBRARY_PATH", "EASL_CAPTURE_VIEWER_LIB_DIR", "EASL_BROWSER"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE", "DATA"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    loopback()
    config = box.home / "desktop-config"
    config.mkdir()
    root = box.scratch / "board"
    root.mkdir()
    board, endpoint = seed(box.home, root, []), box.home / "s"
    with far_host(box) as (far, path, keys, allow), box.daemon("easld", easld, endpoint), ExitStack() as stack:
        (far / ".local/state/easl").mkdir(parents=True)
        (far / ".local/state/easl/easl.sock").symlink_to(endpoint)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{path}{os.pathsep}{env['PATH']}", EASL_DESKTOP_CONFIG_DIR=str(config), SHELL="/bin/sh")
        rpc(endpoint, "board.open", root=str(root))
        proof = Proof(box, endpoint, board, receipt, save)
        serve("Here", BOTH)
        with socket.socket() as probe:
            require(probe.connect_ex(("127.0.0.1", SHOP)) != 0, "the host's server is this machine's")
        require(not forwards(), "a port leads somewhere before the app runs")

        with proof.viewer("viewer", viewer, display, env):
            # The page, what it asks another server for, and both sockets are the host's.
            shop = proof.tile(f"http://localhost:{SHOP}/", (0, 60, 560, 300))
            proof.reads(shop, SAID, ALL)
            led = forwards()
            require(sorted(led.values()) == [SHOP, LIVE, API], f"ssh leads {led}")
            proof.passed("shown", ports=sorted(led.values()))

            # A server that is not up yet says so, and its page comes by itself.
            late = proof.tile(f"http://127.0.0.1:{LATE}/", (580, 60, 360, 240))
            says = lambda tile: ask(endpoint, "object.reload", dict(id=tile, timeoutMs=20000)).get("failed")
            require((said := says(late)) == "connection refused", f"a server that is not up: {said}")
            # What this machine has at a port is what a tile there shows.
            both = proof.tile(f"http://localhost:{BOTH}/", (580, 320, 360, 240))
            proof.reads(both, "document.title", f"Here {BOTH}")
            proof.shot("waits")
            (keys / "late").touch()
            proof.reads(late, "document.title", f"Host {LATE}")
            require(BOTH not in forwards().values(), "a port that this machine has was taken")
            proof.shot("shown")
            proof.passed("late", said=said)

            # Every connection is lost. The board comes back, and with it the ports.
            for process in connections():
                # One ends with another.
                with suppress(ProcessLookupError):
                    os.kill(process, signal.SIGKILL)
            proof.ends("the lost connections", lambda: led.keys() & forwards().keys(), 5)
            proof.wait("the ports are back", lambda: require(
                {SHOP, API, LIVE, LATE} <= set(forwards().values()), f"{forwards()}"), 60)
            proof.reads(shop, SAID, ALL, 60)
            require(proof.page(shop, "ask()") == "7 orders", "the API does not answer")
            proof.passed("lost_connection")

            # The host refuses, and the tile says so.
            allow(False)
            barred = proof.tile(f"http://localhost:{BARRED}/", (0, 380, 560, 230))
            require((said := says(barred)) == "the host does not allow port forwarding", f"refused: {said}")
            proof.shot("refused")
            allow(True)
            proof.passed("refused", said=said)

            # The ports go with the tiles, after a while.
            for tile in (late, both, barred):
                proof.call("object.delete", board=board, id=tile)
            took = proof.ends("the other tiles", lambda: {LATE, BARRED} & set(forwards().values()), GRACE_S + 15)
            require(took > GRACE_S / 2, f"the ports went after {took} s")
            require(sorted(forwards().values()) == [SHOP, LIVE, API], f"the tile that is left has {forwards()}")
            proof.reads(shop, SAID, ALL)
            proof.call("object.delete", board=board, id=shop)
            last = proof.ends("the last tile", forwards, GRACE_S + 15)
            proof.passed("tiles_gone", others_s=took, last_s=last)

            shop = proof.tile(f"http://localhost:{SHOP}/", (0, 60, 560, 300))
            proof.reads(shop, SAID, ALL)
            proof.window.quit()
            proof.passed("quit", took_s=proof.ends("the app that quit", connections, 5))

        with proof.viewer("viewer-killed", viewer, display, env) as process:
            proof.reads(shop, SAID, ALL)
            process.kill()
            process.wait()
            proof.passed("killed", took_s=proof.ends("the app that was killed", connections, 5))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, journey, "A board over SSH shows its host's servers", dict(ok=False, frames=[], cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
