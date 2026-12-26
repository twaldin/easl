#!/usr/bin/env python3
"""Prove the Linux package in a private home that has no easld and no zmx: installing, a board there with a terminal that
outlives the app, starting from the desktop entry, coming back to the last host and tabs over SSH, one window for every
launch, updating from a stand-in for GitHub, once when asked and once by itself, and uninstalling. Then prove it in a
home whose own easld runs, and for an app that was only unpacked."""

import argparse
from contextlib import ExitStack
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tarfile
import threading

sys.dont_write_bytecode = True

from PIL import ImageChops, ImageOps

from prove_x11 import (SIGNALS, Window, board_id, card, interrupts, isolate, record, require, rpc, seed,
                       software_display, until)

PACKAGING = Path(__file__).resolve().parents[1] / "packaging"
ARCHIVE, SUMS = "easl-desktop-linux-x64.tar.gz", "SHA256SUMS.txt"
HOST = "deckbox"
# The remote command is all that follows `-- HOST`, for a shell there.
FAKE_SSH = """#!/bin/sh
if [ -e "$HOME/ssh-down" ]; then
  echo "ssh: connect to host deckbox port 22: No route to host" >&2
  exit 255
fi
while [ "$1" != -- ]; do shift; done
shift 2
exec sh -c "$*"
"""


def loopback():
    """Bring up this network namespace's own 127.0.0.1."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        request = struct.pack("16sh14x", b"lo", 0)
        flags = struct.unpack("16sh14x", fcntl.ioctl(sock, 0x8913, request))[1]  # SIOCGIFFLAGS
        fcntl.ioctl(sock, 0x8914, struct.pack("16sh14x", b"lo", flags | 1))  # SIOCSIFFLAGS, IFF_UP


def words(image, box):
    """The words in `box` of `image`, with the center of each."""
    ink = ImageOps.invert(image.crop(box).convert("L"))
    ink = ImageOps.autocontrast(ink.resize((4 * ink.width, 4 * ink.height)))
    with BytesIO() as png:
        ink.save(png, format="PNG")
        read = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "11", "tsv"], input=png.getvalue(),
                              env=dict(os.environ, OMP_THREAD_LIMIT="1"), capture_output=True, timeout=10, check=True)
    found = []
    for line in read.stdout.decode().splitlines()[1:]:
        left, top, width, height, _, text = line.split("\t")[6:]
        if text.strip():
            found.append((text.strip(), (box[0] + (int(left) + int(width) // 2) // 4,
                                         box[1] + (int(top) + int(height) // 2) // 4)))
    return found


class Releases:
    """GitHub's list of releases, and their files, on this namespace's own loopback."""

    def __init__(self, stack):
        releases = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                releases.requests.append(self.path)
                body = releases.files.get(self.path)
                self.send_response(200 if body is not None else 404)
                self.send_header("Content-Length", str(len(body or b"")))
                self.end_headers()
                self.wfile.write(body or b"")

            def log_message(self, *_):
                pass

        self.files, self.requests = {}, []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        stack.callback(self.server.shutdown)

    def publish(self, version, archive, digest):
        tag = f"desktop-v{version}"
        self.files[f"/{tag}/{ARCHIVE}"] = archive
        self.files[f"/{tag}/{SUMS}"] = f"{digest}  {ARCHIVE}\n".encode()
        assets = [dict(name=name, browser_download_url=f"{self.url}/{tag}/{name}") for name in (ARCHIVE, SUMS)]
        self.files["/releases"] = json.dumps([
            dict(tag_name="v99.0.0", html_url=self.url, assets=[]),
            dict(tag_name=tag, html_url=f"{self.url}/{tag}", draft=False, prerelease=False, assets=assets),
        ]).encode()


class Proof:
    def __init__(self, box, display, env, receipt, save):
        self.box, self.display, self.env, self.receipt, self.save = box, display, env, receipt, save
        self.config = box.home / ".config/easl-desktop"
        self.window = self.proc = None

    def shot(self, name, check=lambda image: None, timeout=15):
        def probe():
            image = self.window.capture()
            image.save(self.box.out / f"{name}.png")  # The last one says why a check failed.
            check(image)
            return image

        image = until(name, self.proc, probe, timeout=timeout)
        self.receipt["frames"][name] = f"{name}.png"
        self.save()
        return image

    def footer(self, timeout, *expected, slim=False):
        """Waits until the footer says `expected`, and returns where its last word is."""
        win = self.window
        rows = (win.height - 32, win.height) if slim else (win.canvas_height, win.canvas_height + 24)

        def probe():
            found = words(win.capture(), (win.width // 2, rows[0], win.width, rows[1]))
            texts = [text for text, _ in found]
            for start in range(len(texts)):
                if texts[start:start + len(expected)] == list(expected):
                    return found[start + len(expected) - 1][1]
            raise AssertionError(f"footer says {texts}, not {expected}")

        return until(" ".join(expected), self.proc, probe, timeout=timeout)

    def click(self, x, y):
        self.window.xdo("mousemove", "--window", self.window.id, x, y, "click", 1)

    def launch(self, stack, name, *command):
        self.proc, self.log = stack.enter_context(self.box.child(name, *command, env=self.env))
        self.window = Window(self.box, self.display, self.proc)

    def quit(self):
        self.window.xdo("mousemove", "--window", self.window.id, 5, 5)
        self.window.xdo("key", "ctrl+q")
        require(self.proc.wait(timeout=10) == 0, "the app did not quit cleanly")

    def session(self):
        path = self.config / "session.json"
        require(path.is_file(), "no session saved")
        return json.loads(path.read_text())


def tree(root):
    """Every file and link under `root`, with what it holds."""
    found = {}
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            found[str(path.relative_to(root))] = os.readlink(path)
        elif path.is_file():
            found[str(path.relative_to(root))] = hashlib.sha256(path.read_bytes()).hexdigest()
    return found


def running(program, below):
    """The IDs of the processes that run a file named `program` below `below`, also one that is deleted since."""
    found = []
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            exe = Path(os.readlink(proc / "exe").removesuffix(" (deleted)"))
        except OSError:
            continue
        if exe.name == program and below in exe.parents:
            found.append(int(proc.name))
    return found


def end_left(box):
    """Ends an easld whose app did not quit by itself, and the terminals, which outlive both."""
    for program in ("easld", "zmx"):
        for pid in running(program, box.scratch):
            os.kill(pid, signal.SIGKILL)


def same_board(before, window):
    def check(image):
        box = (0, 0, window.width, window.canvas_height - 90)
        difference = ImageChops.difference(before.crop(box), image.crop(box)).convert("L").point(lambda v: 255 * (v > 24))
        changed = sum(difference.getdata()) // 255
        require(changed < 400, f"{changed} pixels differ from the board as it was left")

    return check


def journey(box, viewer, easld, receipt, save, *, zmx):
    for key in ("PATH", "TESSDATA_PREFIX"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    os.environ.update(box.env)
    version = subprocess.run([viewer, "--version"], capture_output=True, text=True, check=True).stdout.split()[1]
    newer, newest = "8" + version[1:], "9" + version[1:]
    require(version.encode() in viewer.read_bytes(), "the version is not in the binary")

    def package(name, binary):
        directory = box.scratch / name
        directory.mkdir()
        slim = directory / "easl-desktop"
        slim.write_bytes(binary)
        subprocess.run([PACKAGING / "package-linux.sh", slim, easld, zmx, directory], check=True, capture_output=True,
                       timeout=120)
        slim.unlink()
        return directory / ARCHIVE

    stripped = box.scratch / "stripped"
    subprocess.run(["strip", "-o", stripped, viewer], check=True, timeout=120)
    binary = stripped.read_bytes()
    archive = package("release", binary)
    # The next releases: the same code, which calls itself newer.
    update, latest = (package(name, binary.replace(version.encode(), name.encode())).read_bytes() for name in (newer, newest))
    unpacked = box.scratch / "unpacked"
    with tarfile.open(archive) as tar:
        tar.extractall(unpacked, filter="data")
    if validate := shutil.which("desktop-file-validate"):
        subprocess.run([validate, unpacked / "easl-desktop.desktop"], check=True)

    # What was there before: an install by hand, and files that are none of the installer's business.
    data, link = box.home / ".local/share", box.home / ".local/bin/easl-desktop"
    by_hand = (link, data / "applications/easl-desktop.desktop")
    foreign = {path: path.name for path in (data / "icons/hicolor/128x128/apps/other.png", link.with_name("easld-notes"),
                                            data / "applications/easl-next.desktop")}
    for path in (*by_hand, *foreign):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(path.name)
    bare = dict(box.env, PATH="/usr/bin:/bin")
    require(not any(shutil.which(name, path=bare["PATH"]) for name in ("easld", "zmx")),
            "this machine has easld or zmx in /usr/bin")
    (box.home / ".bun/bin").mkdir(parents=True)
    (box.home / ".bun/bin/bun").symlink_to(shutil.which("bun"))
    installed = subprocess.run([unpacked / "install-linux.sh"], env=bare, capture_output=True, text=True, timeout=60)
    require(installed.returncode == 0, f"the installer failed: {installed.stderr}")
    root = data / "easl-desktop"
    companions = {link.with_name("easld"): "easld", link.with_name("zmx"): "zmx", link.with_name("easl"): "easl",
                  box.home / ".local/share/easl": "resources"}
    require(os.readlink(root / "current") == version and all(
        os.readlink(path) == str(root / "current" / name) for path, name in {link: "easl-desktop", **companions}.items()),
        "the links do not lead to the installed version")
    for path in by_hand:
        require(path.with_name(f"{path.name}.before-{version}").read_text() == path.name, f"{path.name} was lost")
    again = subprocess.run([unpacked / "install-linux.sh"], env=bare, capture_output=True, text=True, timeout=60)
    require(again.returncode == 0 and "Moved" not in again.stdout and "Kept" not in again.stdout,
            f"installing again took its own files for another's: {again.stdout}")
    first = os.readlink(root / "current")
    require(first != version and (root / version / "easl-desktop").is_file(), "installing again took the open app's files")
    require(all(path.read_text() == text for path, text in foreign.items()), "a file it does not know changed")
    entry = (data / "applications/easl-desktop.desktop").read_text()
    if validate:
        subprocess.run([validate, data / "applications/easl-desktop.desktop"], check=True)
    command = shlex.split(next(line for line in entry.splitlines() if line.startswith("Exec="))[5:])
    require(command == [str(link)], f"the desktop entry runs {command}")
    receipt["cases"]["install"] = dict(version=version, output=installed.stdout.replace(str(box.scratch), "<scratch>"),
                                       files=sorted(tree(box.home / ".local")))
    save()

    bindir = box.home / "bin"
    bindir.mkdir()
    (bindir / "ssh").write_text(FAKE_SSH)
    (bindir / "ssh").chmod(0o755)
    roots = [box.scratch / name for name in ("Alpha", "Beta", "Gamma")]
    for path in roots:
        path.mkdir()
    boards = [seed(box.home, path, (
        card("obj_one", "note", (0, 0, 320, 200), 1, 1, title=path.name, markdown=f"# {path.name}"),
        card("obj_two", "note", (420, 260, 320, 200), 2, 1, title="Second", markdown="Text"),
    )) for path in roots]
    require(boards == [board_id(path) for path in roots], "unexpected board IDs")

    with ExitStack() as stack:
        stack.callback(end_left, box)
        endpoint = box.home / "host.sock"
        stack.enter_context(box.daemon("easld", easld, endpoint))
        for path in roots:
            rpc(endpoint, "board.open", root=str(path))
        releases = Releases(stack)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bindir}:/usr/bin:/bin", SHELL="/bin/bash",
                   EASL_DESKTOP_RELEASES_URL=f"{releases.url}/releases")
        proof = Proof(box, display, env, receipt, save)
        remote = ("--ssh", HOST, "--host-socket", str(endpoint))

        def says(*expected, box):
            def check(image):
                text = " ".join(word for word, _ in words(image, box))
                require(all(part in text for part in expected), f"it says: {text}")

            return check

        # A new user, who has nothing: a board on this machine, and a terminal on it.
        local, project = box.home / ".local/state/easl/easl.sock", box.home / "Project"
        proof.launch(stack, "local", *command)
        card_box = (340, 240, 620, 370)
        image = proof.shot("00-local", says("open", "boards", "New", box=card_box))
        require(running("easld", root / first), "not the easld that came with the app")
        proof.click(*next(at for text, at in words(image, card_box) if text == "New"))
        # The button alone: it is dark on white, which OCR does not read beside the rest.
        proof.shot("00-new-board", says("Create", box=(652, 146, 712, 168)))
        proof.window.xdo("type", "--delay", 20, project.name)
        proof.window.xdo("key", "Return")
        until("the board", proof.proc, lambda: require(proof.session()["tabs"][0]["title"] == project.name, "not open"))
        (box.home / ".bash_profile").write_text('PS1="this shell is ready " HISTFILE=\n')
        prompt = says("shell", box=(20, 90, 800, 500))
        proof.window.xdo("key", "ctrl+t")
        proof.shot("00-terminal", prompt)
        require(running("zmx", root / first), "not the zmx that came with the app")

        def enter(line, made):
            proof.click(proof.window.width // 2, proof.window.canvas_height // 2)
            proof.window.xdo("type", "--delay", 20, line)
            proof.window.xdo("key", "Return")
            path = project / made
            until(made, proof.proc, lambda: require(path.is_file() and path.read_text().endswith("\n"), f"no {made}"))
            return path.read_text().split()

        shell, found = enter("echo $$ $(command -v easl) >shell", "shell")
        require(found == str(box.home / ".local/share/easl/bin/easl"), f"the terminal's easl is {found}")
        enter("easl board.list >boards", "boards")
        require(proof.session()["tabs"][0]["board"] in (project / "boards").read_text(), "the easl command did not answer")
        proof.window.xdo("key", "ctrl+shift+Escape")
        proof.quit()
        require(not running("easld", root) and Path(f"/proc/{shell}").is_dir(), "quitting left easld or ended the terminal")
        receipt["cases"]["local"] = dict(easld="own", terminal="kept", easl=found.replace(str(box.scratch), "<scratch>"))
        save()

        # Boards on another host beside it, from the menu of this one and by keyboard.
        proof.launch(stack, "first", *command)
        proof.shot("00-terminal-back", prompt)
        proof.click(*proof.footer(20, "This", "Computer"))
        menu_box = (372, 342, 654, 608)
        image = proof.shot("00-machine", says("This Computer", "Connected", "Boards", project.name, "Open Board", "New Board",
                                              "Machines", "Add Machine", box=menu_box))
        proof.click(*next(at for text, at in words(image, menu_box) if text == "Add"))
        # It asks for the way there at once, with the keys in the first field.
        proof.shot("00-connect", says("Connect to a Machine", "Over SSH Command Machine Socket (optional)", box=(245, 60, 715, 264)))
        # As above, dark on white.
        proof.shot("00-connect-button", says("Connect", box=(632, 268, 702, 298)))
        proof.window.xdo("type", "--delay", 20, HOST)
        proof.window.xdo("key", "Tab")
        proof.window.xdo("type", "--delay", 20, str(endpoint))
        proof.window.xdo("key", "Return")
        host = dict(kind="ssh", target=HOST, socket=str(endpoint))

        def remote_tabs():
            return [tab["board"] for tab in proof.session()["tabs"] if tab["host"] == host]

        until("first board", proof.proc, lambda: require(remote_tabs(), "not open"))
        opened = remote_tabs()
        boards.sort(key=lambda board: board not in opened)
        for count, board in enumerate(boards[1:], 2):
            second = subprocess.run([link, *remote, "--board", board], env=env, capture_output=True, timeout=20)
            require(second.returncode == 0, f"the second launch failed: {second.stderr}")
            until("handed over", proof.proc, lambda: require(len(remote_tabs()) == count, "no tab for it"))
        again = subprocess.run([link, *remote, "--board", boards[1]], env=env, capture_output=True, timeout=20)
        require(again.returncode == 0, "launching for an open tab failed")
        until("its tab", proof.proc, lambda: require(proof.session()["active"] == 2, "the tab did not come forward"))
        Window(box, display, proof.proc)  # Still the one window.
        session = proof.session()
        require(session["host"] == host and remote_tabs() == boards and len(session["tabs"]) == 1 + len(boards),
                f"unexpected session: {session}")
        proof.window.xdo("mousemove", "--window", proof.window.id, 480, 300, "keydown", "ctrl", "click", 5, "keyup", "ctrl")
        proof.window.drag((480, 300), (560, 340))
        proof.window.xdo("mousemove", "--window", proof.window.id, 5, 5)
        until("camera at rest", proof.proc, lambda: require(
            proof.window.capture().tobytes() == proof.window.capture().tobytes(), "still moving"))
        left = proof.shot("01-left")
        proof.quit()
        receipt["cases"]["handed"] = dict(tabs=len(boards), windows=1)

        proof.launch(stack, "from-entry", *command)
        proof.shot("02-back-from-the-desktop-entry", same_board(left, proof.window))
        require(proof.session() == session, "the session changed by reopening it")
        proof.quit()

        (box.home / "ssh-down").touch()
        proof.launch(stack, "unreachable", *command)

        proof.shot("03-unreachable", says(f"connect to host {HOST}", "No route to host", box=(245, 60, 620, 298)), timeout=25)
        (box.home / "ssh-down").unlink()
        proof.shot("04-host-back", same_board(left, proof.window), timeout=40)
        receipt["cases"]["unreachable"] = dict(offered=True, came_back=True)
        save()

        good = hashlib.sha256(update).hexdigest()
        releases.publish(newer, update, "0" * 64)
        # The app found no server as it started, and looks again in an hour. Its menu asks now.
        menu = proof.window
        proof.click(30, menu.height - 10)
        place = until("the menu's item", proof.proc, lambda: next(
            (at for text, at in words(menu.capture(), (0, menu.canvas_height - 220, 420, menu.canvas_height))
             if text.startswith("Updates")), None) or require(False, "no Check for Updates… item"))
        proof.click(*place)
        at = proof.footer(60, "Update", "failed")
        proof.shot("06-checksum-refused")
        require(f"/desktop-v{newer}/{ARCHIVE}" in releases.requests, "the archive was not even fetched")
        require(os.readlink(root / "current") == first and sorted(path.name for path in root.iterdir())
                == sorted((version, first, "current")), "a refused archive left files")
        releases.publish(newer, update, good)
        proof.click(*at)
        at = proof.footer(60, "Restart", "for", newer)
        proof.shot("07-restart-offered")
        require(os.readlink(root / "current") == newer and (root / first).is_dir(), "not installed beside the old one")
        require(os.readlink(f"/proc/{proof.proc.pid}/exe") == str(root / first / "easl-desktop"), "replaced too early")
        proof.click(*at)
        until("the new version runs", proof.proc, lambda: require(
            os.readlink(f"/proc/{proof.proc.pid}/exe") == str(root / newer / "easl-desktop"), "still the old one"), timeout=15)
        proof.window = until("its window", proof.proc, lambda: Window(box, display, proof.proc))
        proof.shot("08-updated", same_board(left, proof.window))
        require(proof.session() == session, "the update lost the tabs")

        # The terminal ran all the time, and the new version's easld has it now.
        proof.window.xdo("key", "ctrl+1")
        proof.shot("09-terminal-after-the-update", prompt)
        require(running("easld", root / newer) and not running("easld", root / first), "not the new version's easld")
        require(enter("echo $$ >after", "after") == [shell], "the terminal is another one")
        proof.window.xdo("key", "ctrl+shift+Escape")
        proof.quit()
        receipt["cases"]["update"] = dict(refused=True, installed=newer, requests=len(releases.requests), terminal="kept")
        save()

        # Six hours later, without a click. The terminal's zmx is from two versions ago.
        releases.publish(newest, latest, hashlib.sha256(latest).hexdigest())
        (proof.config / "update.json").unlink()
        proof.launch(stack, "by-itself", *command)
        proof.footer(60, "Restart", "for", newest)
        proof.shot("10-by-itself")
        require(os.readlink(f"/proc/{proof.proc.pid}/exe") == str(root / newer / "easl-desktop"), "it did not wait")
        require(sorted(path.name for path in root.iterdir()) == sorted((first, newer, newest, "current")),
                "a version that runs is gone, or one that does not is left")
        proof.quit()
        proof.launch(stack, "next-start", *command)
        require(os.readlink(f"/proc/{proof.proc.pid}/exe") == str(root / newest / "easl-desktop"), "the next start is the old one")
        proof.window.xdo("key", "ctrl+1")
        proof.shot("11-terminal-after-two-updates", prompt)
        require(enter("echo $$ >again", "again") == [shell], "the terminal is another one")
        proof.window.xdo("key", "ctrl+shift+Escape")
        proof.quit()
        receipt["cases"]["by_itself"] = dict(installed=newest, kept=[first, newer], terminal="kept")

    before = tree(box.home)
    removed = subprocess.run([root / "current/install-linux.sh", "--uninstall"], capture_output=True, text=True, timeout=30)
    require(removed.returncode == 0, f"uninstalling failed: {removed.stderr}")
    after = tree(box.home)
    made = {str(path.relative_to(box.home)) for path in (link, data / "applications/easl-desktop.desktop", *companions)}
    kept = {path: text for path, text in before.items() if not path.startswith(".local/share/easl-desktop/")
            and path not in made
            and not (path.startswith(".local/share/icons/") and "easl-desktop" in path)}
    require(after == kept and not root.exists(), f"left or lost: {sorted(set(after) ^ set(kept))}")
    receipt["cases"]["uninstall"] = dict(kept=sorted(path for path in after if path.startswith(".local")))
    save()
    own_easld(box, unpacked, box.scratch / newer / ARCHIVE, easld, zmx, receipt, save)
    only_unpacked(box, unpacked, newest, latest, receipt, save)


def own_easld(box, unpacked, update, easld, zmx, receipt, save):
    """A home whose own easld runs, as a service's does, with a zmx elsewhere on PATH and its own files for agents:
    installing, updating, and uninstalling leave them alone, and the app uses that easld."""
    home, state = box.scratch / "own", box.scratch / "own/.local/state/easl"
    daemon, tool, files = home / ".local/bin/easld", home / "tools/zmx", home / ".local/share/easl/bin/easl"
    for path, source in ((daemon, easld), (tool, zmx), (files, PACKAGING / "easl")):
        path.parent.mkdir(parents=True)
        shutil.copy(source, path)
    own = {path: path.stat() for path in (daemon, tool, files)}
    env = dict(box.env, HOME=str(home), PATH=f"{tool.parent}:/usr/bin:/bin")

    def installer(directory, *args):
        done = subprocess.run([directory / "install-linux.sh", *args], env=env, capture_output=True, text=True, timeout=60)
        require(done.returncode == 0, f"the installer failed: {done.stderr}")
        require(service.poll() is None and os.readlink(f"/proc/{service.pid}/exe") == str(daemon),
                "the easld that ran was stopped or replaced")
        for path, was in own.items():
            now = path.stat()
            require((now.st_ino, now.st_mtime_ns) == (was.st_ino, was.st_mtime_ns), f"{path} is another file")
        return done.stdout

    with ExitStack() as stack:
        stack.callback(end_left, box)
        service, _ = stack.enter_context(box.child("own-easld", daemon, "--home", state, env=env))
        until("its easld", service, lambda: require((state / "easl.sock").is_socket(), "no socket"))
        said = installer(unpacked)
        require(all(f"Kept {path}\n" in said for path in (daemon, tool, files.parents[1])), f"the installer said: {said}")
        require(sorted(path.name for path in daemon.parent.iterdir()) == ["easl", "easl-desktop", "easld"],
                "the installer linked over a zmx on PATH")

        display, shown = software_display(box, stack, name="own-xvfb")
        proof = Proof(box, display, dict(shown, HOME=env["HOME"], PATH=env["PATH"]), receipt, save)

        def connected(image):
            text = " ".join(word for word, _ in words(image, (340, 240, 620, 370)))
            require("open boards" in text, f"it says: {text}")

        proof.launch(stack, "own", home / ".local/bin/easl-desktop")
        proof.shot("12-own-easld", connected)
        require(running("easld", box.scratch) == [service.pid], "the app started another easld")
        proof.quit()

        newer = box.scratch / "unpacked-next"
        with tarfile.open(update) as tar:
            tar.extractall(newer, filter="data")
        installer(newer, "--quiet")
        installer(newer, "--uninstall")
        require([path.name for path in daemon.parent.iterdir()] == ["easld"], "uninstalling left or took a command")
    receipt["cases"]["own_easld"] = dict(installed="kept", updated="kept", uninstalled="kept", used=True)


def only_unpacked(box, unpacked, newest, latest, receipt, save):
    """A home where the app was never installed, only started from the folder it was unpacked in: the first update
    installs it, and that folder starts the new version."""
    home = box.scratch / "bare"
    home.mkdir()
    app, installed = unpacked / "easl-desktop", home / f".local/share/easl-desktop/{newest}/easl-desktop"
    with ExitStack() as stack:
        stack.callback(end_left, box)
        releases = Releases(stack)
        releases.publish(newest, latest, hashlib.sha256(latest).hexdigest())
        display, shown = software_display(box, stack, name="bare-xvfb")
        proof = Proof(box, display, dict(shown, HOME=str(home), PATH="/usr/bin:/bin",
                                         EASL_DESKTOP_RELEASES_URL=f"{releases.url}/releases"), receipt, save)
        proof.launch(stack, "unpacked", app)
        at = proof.footer(60, "Restart", "for", newest, slim=True)
        proof.shot("13-only-unpacked")
        require(app.is_symlink() and not (unpacked / ".easl-update").exists(), "its folder does not lead to the new version")
        require(running("easld", unpacked), "the app's easld was taken from it")
        proof.click(*at)
        until("the new version runs", proof.proc, lambda: require(
            os.readlink(f"/proc/{proof.proc.pid}/exe") == str(installed), "still the old one"), timeout=15)
        proof.window = until("its window", proof.proc, lambda: Window(box, display, proof.proc))
        proof.quit()
        proof.launch(stack, "unpacked-again", app)
        require(os.readlink(f"/proc/{proof.proc.pid}/exe") == str(installed), "the folder starts another version")
        proof.quit()
    receipt["cases"]["only_unpacked"] = dict(installed=newest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--scratch-parent", type=Path, default=Path("/tmp"))
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        loopback()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "Install and update on private X11",
               dict(ok=False, frames={}, cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
