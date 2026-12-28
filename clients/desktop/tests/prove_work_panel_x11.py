#!/usr/bin/env python3
"""Prove the work panel on private X11 and easld: its rows, an action that runs once, how often it redraws, and that
its commands end with it, on this machine and behind a stand-in for `ssh`."""

import argparse
from contextlib import ExitStack, contextmanager
import datetime
import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time

sys.dont_write_bytecode = True

import prove_m10_x11 as m10
import prove_m11_x11 as m11
from prove_x11 import (SIGNALS, Window, interrupts, isolate, object_on, record, require, rpc, save_json,
                       seed, software_display, terminal_damage, until)

SCREEN = (1920, 1320)
WIDTH = 380
TARGET = "remote-host"
SSHD = shutil.which("sshd", path=os.pathsep.join((os.environ.get("PATH", os.defpath), "/usr/sbin", "/sbin")))
# A color of the picture's, which nothing else on the screen has.
BAR = (90, 140, 190)
# What ends within this long of the panel is prompt.
PROMPT_S = 1
REST_S = 70
# As sshd does, it only closes the pipes of a command whose connection is gone.
FAKE_SSH = """#!{python}
import os, subprocess, sys, threading
words = sys.argv[1:]
if "-G" in words:
    os.execv("/usr/bin/ssh", ["ssh", *words])
command = " ".join(words[words.index("--") + 2:])
far = subprocess.Popen(["/bin/sh", "-c", command], env=dict(os.environ, HOME={home!r}), stdin=subprocess.PIPE,
                       stdout=subprocess.PIPE, start_new_session=True)
def pump(source, sink, last):
    while data := os.read(source, 65536):
        while data:
            data = data[os.write(sink, data):]
    if last:
        os._exit(far.wait())
    os.close(sink)
threading.Thread(target=pump, args=(0, far.stdin.fileno(), False), daemon=True).start()
try:
    pump(far.stdout.fileno(), 1, True)
except BrokenPipeError:
    os._exit(1)
"""
FEED = """#!/bin/sh
echo read >> "$HOME/reads"
cat "$HOME/feed.json"
"""
FINISH = """#!/bin/sh
echo finished >> "$HOME/finished"
while [ ! -e "$HOME/gate" ]; do sleep .05; done
cp "$HOME/after.json" "$HOME/feed.json"
"""
RELEASE = """#!/bin/sh
echo "$1" >> "$HOME/released"
"""
# Never answers, and leaves a process of its own behind.
STALL = """#!/bin/sh
sleep 4321 &
sleep 4321
"""


def ago(minutes):
    at = datetime.datetime.now(datetime.UTC) - datetime.timedelta(minutes=minutes)
    return at.strftime("%Y-%m-%dT%H:%M:%SZ")


def feed(home, *, todo=True):
    item = lambda id, title, state, **more: dict(id=id, title=title, state=state, **more)
    rotate = item("todo:key", "Rotate the staging signing key", "needs_you", status="to-do", project="platform",
                  at=ago(190), copy="rotate-key --staging",
                  steps=["Create the new key", "Paste it in the settings", "Restart the signer"],
                  actions=[dict(id="done", label="Done", command=[str(home / "work-bin/finish")])])
    # Two rows by one name, which a feed should not print, each with an action of its own.
    release = [item("release", title, "ready", actions=[
        dict(id="go", label=label, command=[str(home / "work-bin/release"), label.lower()])])
        for title, label in (("Version 2.1 is built", "Deploy"), ("Version 2.0 still runs", "Rollback"))]
    invoice = item("todo:invoice", "Reply about the invoice", "needs_you", status="to-do", at=ago(1500))
    # An agent with no tile, whose row opens.
    harbor = item("owner:harbor", "harbor", "working", detail="Moves the nightly backups", at=ago(2), since=ago(200),
                  facts=["7 subagents"], said="The first volume is copied.", sections=[
                      dict(id="subagents", title="Subagents", total=7, items=[
                          item(f"sub:{name}", name, "working", at=ago(3), detail=f"Copies {name.lower()}",
                               task=f"Copy the {name.lower()} volume and restore one file from it")
                          for name in ("Alpha", "Bravo", "Delta", "Golf", "Hotel", "Kilo", "Lima")])])
    return dict(version=1, sections=[
        dict(id="needs_you", title="Needs you", total=2 if todo else 1, items=[*[rotate] * todo, invoice]),
        dict(id="agents", title="Agents", total=2, items=[
            harbor,
            item("owner:atlas", "atlas", "working", object="obj_atlas", project="search",
                 detail="Copying shard 14 of 32", progress=dict(done=14, total=32), at=ago(42))]),
        dict(id="review", title="To look at", total=3, items=[
            item("card:latency", "Latency before and after", "ready", project="search",
                 image=str(home / "pictures/chart.png"), at=ago(35)),
            # From the board's folder, where the second is not.
            item("card:shards", "Shard sizes", "ready", project="search", image="shots/shards.png", at=ago(36)),
            item("card:gone", "Nightly benchmark", "ready", project="search", image="shots/gone.png", at=ago(37))]),
        dict(id="releases", title="Releases", total=2, items=release),
        dict(id="prs", title="Pull requests", total=3, items=[
            item("repo:search", "acme/search", "failed", items=[
                item("pr:412", "#412 Move shard copies off the hot path", "failed", status="checks failed",
                     at=ago(18), url="https://example.com/412"),
                item("pr:409", "#409 Keep the old index readable", "waiting", status="checks running", at=ago(50),
                     url="https://example.com/409")]),
            item("repo:web", "acme/web", "ready", items=[
                item("pr:88", "#88 Empty states", "ready", status="ready to merge", at=ago(300),
                     url="https://example.com/88")])]),
        dict(id="tickets", title="Tickets", total=9, asOf=ago(26), error="Tracker did not answer", items=[
            item("ticket:31", "Stale results after a delete", "working", status="in progress", at=ago(120),
                 url="https://example.com/31"),
            item("ticket:7", "Keyboard focus lost in dialogs", "waiting", status="needs review", at=ago(3200))]),
        dict(id="slack", title="Slack", total=0, items=[]),
        dict(id="due", title="Coming up", total=2, items=[
            item("due:review", "Quarterly access review", "failed", status="overdue", at=ago(2000)),
            item("due:renew", "Renew the test certificate", "waiting", at=ago(-4000))])])


def tiles():
    def card(id, kind, frame, z, **props):
        return dict(id=id, type=kind, frame=dict(zip("xywh", frame)), rev=1, z=z, props=props)

    def terminal(id, frame, z, name, kind, title, state, **more):
        return card(id, "terminal", frame, z, title=title, cwd="/", command=["true"], name=name,
                    agent=dict(kind=kind), lifecycle=dict(state=state, **more))

    return [
        terminal("obj_atlas", (0, 0, 560, 360), 1, "atlas", "claude", "Migrate the index", "working"),
        terminal("obj_birch", (600, 0, 560, 360), 2, "birch", "codex", "Release notes", "blocked",
                 message="approve: publish the notes?"),
        terminal("obj_cedar", (0, 400, 560, 360), 3, "cedar", "omp", "Tidy the docs", "idle"),
        card("obj_ask", "question", (600, 400, 420, 320), 4, question="Ship the new index to the canary group?",
             status="open", options=[dict(id="yes", label="Ship it"), dict(id="wait", label="Wait for Monday")],
             recommended="yes", asker=dict(name="atlas", tile="obj_atlas")),
        card("obj_plan", "note", (0, 800, 420, 220), 5, title="Plan", markdown="Canary, ten percent, everyone."),
    ]


def lay_out(home, *, stall):
    """The commands and the `work.json` of the host whose home is `home`."""
    commands = home / "work-bin"
    commands.mkdir()
    for name, text in (("feed", FEED), ("finish", FINISH), ("release", RELEASE),
                       ("stall", STALL)):
        (commands / name).write_text(text)
        (commands / name).chmod(0o700)
    # Beside the board's folder, not in it.
    (home / "pictures").mkdir()
    chart(home / "pictures/chart.png")
    save_json(home / "feed.json", feed(home))
    save_json(home / "after.json", feed(home, todo=False))
    (home / ".config/easl").mkdir(parents=True)
    runs = [dict(run=[str(commands / "feed")], every=10)]
    if stall:
        runs.append(dict(run=[str(commands / "stall")], every=10))
    save_json(home / ".config/easl/work.json", dict(feeds=runs))


def lines(path):
    return path.read_text().splitlines() if path.exists() else []


def processes(*homes):
    """The panel's processes for the hosts at `homes`: its shells, the fixture's commands, and what they started."""
    found = {}
    marks = tuple(b"HOME=%s" % os.fsencode(home) for home in homes)
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            command, environ = (entry / "cmdline").read_bytes(), (entry / "environ").read_bytes().split(b"\0")
        except OSError:
            continue
        if any(mark in environ for mark in marks) and (
                command.startswith(b"sleep\0") or b"/work-bin/" in command or b"kill -s KILL" in command):
            found[int(entry.name)] = command.replace(b"\0", b" ").decode(errors="replace")
    return found


class Proof:
    def __init__(self, box, env, display, board, endpoint, receipt, save):
        self.box, self.env, self.display, self.board, self.endpoint = box, env, display, board, endpoint
        self.receipt, self.save = receipt, save

    @contextmanager
    def launch(self, name, viewer, *link, env=None):
        with self.box.child(name, viewer, *link, "--board", self.board, "--no-recent",
                            env=env or self.env) as (process, self.log):
            self.window = win = Window(self.box, self.display, process)
            win.xdo("windowsize", "--sync", win.id, *SCREEN)
            win.xdo("windowmove", win.id, 0, 0)
            win.width, win.height = SCREEN
            self.wait("board", lambda: require("board.get loaded " in self.log.read_text(), "board not loaded"))
            yield process

    @property
    def panel(self):
        return self.window.width - WIDTH, 0, self.window.width, self.window.height - 32

    def wait(self, label, probe, timeout=20):
        return until(label, self.window.process, probe, timeout=timeout)

    def text(self):
        try:
            return list(m10.text_lines(self.window.capture(), self.panel))
        except subprocess.TimeoutExpired as error:
            # A busy machine reads text slowly, which says nothing about the panel.
            raise AssertionError(str(error)) from None

    def reads(self, *phrases, without=()):
        """Where each of `phrases` is in the panel, once it shows them all and none of `without`."""
        def probe():
            shown = self.text()
            found = [m11.words(None, self.panel, phrase, lines=shown) for phrase in phrases]
            text = m11.normalized(" ".join(line for line, _ in shown))
            for phrase in without:
                require(m11.normalized(phrase) not in text, f"{phrase!r} still shows: {text}")
            return found
        return self.wait(f"the panel reads {phrases}", probe, timeout=40)

    def click(self, at, times=1):
        self.window.xdo("mousemove", "--window", self.window.id, *map(round, at))
        self.window.xdo("click", "--repeat", times, "--delay", 30, 1)

    def press(self, *keys):
        self.window.xdo("key", *keys)

    def toggle(self, key):
        """Presses `key`, which opens or closes the panel, and returns when that shows."""
        left, top, *_ = self.panel
        with terminal_damage(self.window, crop=(left + 1, top + 700, left + 5, top + 704)) as (_, capture):
            before, began = capture().tobytes(), time.monotonic()
            self.press(key)
            while capture().tobytes() == before:
                require(time.monotonic() - began < 10, f"{key} did not change the panel")
                time.sleep(.002)
        return time.monotonic()

    def picture(self):
        """A highlighted row shows its picture, by a whole path or by one from the board's folder. One that is not there
        takes no room."""
        def rows():
            row, below = self.reads("Nightly benchmark", "Releases")
            return m10.center(row), m10.center(below)[1] - m10.center(row)[1]

        def drawn():
            # A row that is not highlighted has a small one.
            return list(self.window.capture().crop(self.panel).getdata()).count(BAR) > 1000

        _, shut = rows()
        for name in ("Latency before and after", "Nightly benchmark", "Shard sizes"):
            [row] = self.reads(name)
            self.click(m10.center(row))
            if name != "Nightly benchmark":
                self.wait(f"the picture of {name}", lambda: require(drawn(), "not drawn"))
                continue
            self.wait("the last picture to go", lambda: require(not drawn(), "still drawn"))

            def no_room():
                _, room = rows()
                require(abs(room - shut) <= 2, f"a picture that is not there takes {room - shut} px")
            self.wait("no room for a picture that is not there", no_room, timeout=60)

    def shot(self, name):
        self.window.capture().save(self.box.out / f"{name}.png")

    def case(self, name, **facts):
        self.receipt["cases"][name] = facts
        self.save()

    def running(self, *homes):
        return self.wait("the panel's commands run", lambda: self.some(processes(*homes)), timeout=40)

    @staticmethod
    def some(found):
        require(any("/stall" in command for command in found.values()), "no command runs")
        return found

    def ends(self, what, homes, since, before=(), within=PROMPT_S):
        """All of the panel's processes end `within` seconds of `since`, but for those that are not in `before`."""
        while left := {pid: text for pid, text in processes(*homes).items() if not before or pid in before}:
            require(time.monotonic() - since < within, f"{what} left processes: {[text[-80:] for text in left.values()]}")
            time.sleep(.01)
        return round((time.monotonic() - since) * 1000)


def rest(proof):
    """An open panel redraws once a minute, for the times it shows, however often its commands run."""
    until("the panel is quiet", proof.window.process, lambda: quiet(proof), timeout=30)
    reads, frames = len(lines(proof.box.home / "reads")), []
    with terminal_damage(proof.window) as damage:
        damage()
        began = time.monotonic()
        while (now := time.monotonic()) - began < REST_S:
            if damage() and (not frames or now - frames[-1] > .5):
                frames.append(now)
            time.sleep(.05)
    gaps = [round(later - sooner, 1) for sooner, later in zip(frames, frames[1:])]
    read = len(lines(proof.box.home / "reads")) - reads
    require(read >= 3, f"the feed was read only {read} times in {REST_S} s")
    require(frames and all(gap > 55 for gap in gaps), f"an open panel redrew {len(frames)} times, {gaps} s apart")
    proof.case("rest", seconds=REST_S, redraws=len(frames), feed_reads=read)


def opening(proof):
    """How long after `h` the panel is gone, and after another is there again."""
    times = {"close_ms": [], "open_ms": []}
    for _ in range(5):
        for taken in times.values():
            began = time.monotonic()
            taken.append(round((proof.toggle("h") - began) * 1000))
    proof.case("opening", **{phase: sorted(taken) for phase, taken in times.items()})


def quiet(proof):
    with terminal_damage(proof.window) as damage:
        damage()
        time.sleep(1)
        require(not damage(), "the panel still redraws")


def journey(box, viewer, easld, receipt, save):
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    # The look that people get, not the one that the older proofs measure.
    config = box.home / "desktop-config"
    config.mkdir()
    save_json(config / "settings.json", dict(serveAgents=False))
    os.environ.clear()
    os.environ.update(box.env)
    root = box.scratch / "board"
    (root / "shots").mkdir(parents=True)
    chart(root / "shots/shards.png")
    board = seed(box.home, root, tiles())
    endpoint = box.home / "s"
    lay_out(box.home, stall=False)
    with box.daemon("easld", easld, endpoint), ExitStack() as stack:
        display, env = software_display(box, stack, screen=SCREEN)
        env = dict(env, EASL_DESKTOP_CONFIG_DIR=str(config), SHELL="/bin/sh")
        rpc(endpoint, "board.open", root=str(root))
        proof = Proof(box, env, display, board, endpoint, receipt, save)
        settings = config / "settings.json"

        with proof.launch("work-panel", viewer, "--socket", endpoint):
            require(not lines(box.home / "reads"), "the feed was read while the panel was closed")
            proof.press("h")
            proof.reads("Rotate the staging signing key", "Copying shard 14 of 32", "acme search",
                        "Tickets", "Coming up", "Quarterly access review")
            proof.shot("panel")
            opening(proof)

            # The question's options open in its row, and one press answers it.
            [ask] = proof.reads("Ship the new index")
            proof.click(m10.center(ask))
            [option] = proof.reads("Ship it")
            proof.shot("question")
            proof.click(m10.center(option))
            proof.press("Return")
            proof.wait("the answer", lambda: require(
                object_on(endpoint, board, "obj_ask")["props"].get("status") == "answered", "still open"))
            proof.reads("Rotate the staging signing key", without=["Ship the new index"])
            proof.case("question", answered_in_place=True)

            # A double click runs the action once. Its row says so until the command ends, and then the feed is read.
            [row] = proof.reads("Rotate the staging signing key")
            proof.click(m10.center(row))
            proof.reads("Paste it in the settings")
            proof.shot("steps")
            [button] = proof.reads("Done")
            proof.click(m10.center(button), times=2)
            proof.wait("the action", lambda: require(lines(box.home / "finished"), "not started"))
            proof.shot("pending")
            reads = len(lines(box.home / "reads"))
            began = time.monotonic()
            (box.home / "gate").touch()
            proof.wait("the next read", lambda: require(len(lines(box.home / "reads")) > reads, "not read again"))
            again = round((time.monotonic() - began) * 1000)
            proof.reads("Reply about the invoice", without=["Rotate the staging signing key"])
            require(lines(box.home / "finished") == ["finished"], "the action ran more than once")
            proof.case("action", runs=1, read_again_ms=again)

            # Of two rows by one name, each has its own button.
            [release] = proof.reads("Version 2.0 still runs")
            proof.window.xdo("mousemove", "--window", proof.window.id, *map(round, m10.center(release)))
            [button] = proof.reads("Rollback")
            proof.click(m10.center(button))
            proof.wait("the release", lambda: require(lines(box.home / "released"), "not started"))
            require(lines(box.home / "released") == ["rollback"], f"Rollback ran {lines(box.home / 'released')}")
            proof.case("same_name", ran="rollback")

            # A group opens below its row, and a picture in the highlighted one.
            [group] = proof.reads("acme search")
            proof.click(m10.center(group))
            proof.reads("Move shard copies")
            proof.picture()
            proof.shot("rows")

            # A fold is kept.
            [tickets] = proof.reads("Tickets")
            proof.click(m10.center(tickets))
            proof.reads("Coming up", without=["Stale results after a delete"])
            proof.wait("the fold", lambda: require(
                json.loads(settings.read_text())["workPanel"]["folded"] == ["tickets"], "not saved"))
            proof.shot("folded")
            # An agent's row opens to a list, which shows its first rows, and a subagent's to what it was asked to do.
            [agent] = proof.reads("Moves the nightly backups")
            proof.click(m10.center(agent))
            proof.reads("The first volume is copied", without=["Copies lima"])
            [rest_of_it] = proof.reads("2 more")
            proof.click(m10.center(rest_of_it))
            [subagent] = proof.reads("Copies lima")
            proof.click(m10.center(subagent))
            proof.reads("restore one file from it")
            proof.shot("agent")
            [agent] = proof.reads("Moves the nightly backups")
            proof.click(m10.center(agent))
            proof.reads("Moves the nightly backups", without=["Copies alpha"])
            proof.case("agent", opened=True)
            # An agent that works is in view, and costs nothing either.
            proof.reads("Copying shard 14 of 32")
            proof.window.xdo("mousemove", "--window", proof.window.id, 300, 1000)
            rest(proof)
            proof.window.quit()

        # Commands that never answer end with the panel, and with the viewer.
        commands = box.home / "work-bin"
        save_json(box.home / ".config/easl/work.json", dict(feeds=[
            dict(run=[str(commands / name)], every=10) for name in ("feed", "stall")]))
        with proof.launch("work-panel-ends", viewer, "--socket", endpoint):
            # The panel was open when the viewer quit, so it is open again. Its commands can start before it is drawn.
            proof.running(box.home)
            proof.reads("Agents")
            closed = proof.ends("closing the panel", [box.home], proof.toggle("h"))
            proof.toggle("h")
            proof.running(box.home)
            closed = max(closed, proof.ends("closing the panel", [box.home], proof.toggle("Escape")))
            proof.toggle("h")
            proof.running(box.home)
            began = time.monotonic()
            proof.window.quit()
            proof.case("processes", close_ms=closed, quit_ms=proof.ends("quitting", [box.home], began))
        with proof.launch("work-panel-killed", viewer, "--socket", endpoint) as process:
            proof.running(box.home)
            began = time.monotonic()
            process.kill()
            process.wait()
            proof.case("killed", end_ms=proof.ends("a killed viewer", [box.home], began, within=3))
        with stand_in(box) as host:
            remote(proof, viewer, "ssh", *host)
        if SSHD:
            with real_sshd(box) as host:
                remote(proof, viewer, "sshd", *host)


def remote(proof, viewer, name, far, path, links):
    """The commands of a board on the host whose home is `far`, with the `ssh` in `path`. `links` finds processes that
    each hold up a link to it."""
    (far / ".local/state/easl").mkdir(parents=True)
    (far / ".local/state/easl/easl.sock").symlink_to(proof.endpoint)
    lay_out(far, stall=True)
    env = dict(proof.env, PATH=f"{path}{os.pathsep}{proof.env['PATH']}")
    homes, took = [proof.box.home, far], {}
    with proof.launch(f"work-panel-{name}", viewer, "--ssh", TARGET, env=env):
        proof.running(far)
        proof.reads("Rotate the staging signing key", "acme search")
        proof.picture()
        proof.shot(name)
        for kind, find in links.items():
            # A link drops: the host is left with nothing of the commands, and they start again.
            before = proof.running(far)
            began = time.monotonic()
            for link in find():
                os.kill(link, signal.SIGKILL)
            took[f"{kind}_lost_ms"] = proof.ends(f"a lost {kind}", homes, began, before)
        proof.running(far)
        took["close_ms"] = proof.ends("closing the panel", homes, proof.toggle("h"))
        proof.toggle("h")
        proof.running(far)
        began = time.monotonic()
        proof.window.quit()
        took["quit_ms"] = proof.ends("quitting", homes, began)
    with proof.launch(f"work-panel-{name}-killed", viewer, "--ssh", TARGET, env=env) as process:
        proof.running(far)
        began = time.monotonic()
        process.kill()
        process.wait()
        took["killed_ms"] = proof.ends("a killed viewer", homes, began)
    proof.case(f"{name}_processes", **took)


def client(home):
    """The local end of the commands' link."""
    return list(processes(home))


@contextmanager
def stand_in(box):
    """A program for `ssh` that ends as one does, on machines without `sshd`."""
    far, path = box.scratch / "remote", box.scratch / "ssh-bin"
    far.mkdir()
    path.mkdir()
    (path / "ssh").write_text(FAKE_SSH.format(python=sys.executable, home=str(far)))
    (path / "ssh").chmod(0o700)
    yield far, path, dict(client=lambda: client(box.home))


@contextmanager
def real_sshd(box):
    """An `sshd` of this user's on this proof's own loopback, with keys of its own and `far` as the home of what it
    runs, and an `ssh` that knows no other host. Neither reads a file of the user's or the system's."""
    far, path, keys = box.scratch / "sshd-remote", box.scratch / "sshd-bin", box.scratch / "sshd-keys"
    for directory in (far, path, keys):
        directory.mkdir(mode=0o700)
    for name in ("host", "user"):
        made = box.run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(keys / name))
        require(made.returncode == 0, f"ssh-keygen: {made.stderr.decode(errors='replace')}")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as any_socket:
        # The proof's network namespace starts with its loopback down: SIOCSIFFLAGS, IFF_UP | IFF_RUNNING.
        fcntl.ioctl(any_socket, 0x8914, struct.pack("16sh", b"lo", 0x41))
    with socket.socket() as free:
        free.bind(("127.0.0.1", 0))
        port = free.getsockname()[1]
    (keys / "known").write_text(f"[127.0.0.1]:{port} {(keys / 'host.pub').read_text()}")
    options = lambda pairs: "".join(f"{name} {value}\n" for name, value in pairs.items())
    (keys / "sshd_config").write_text(options({
        "ListenAddress": f"127.0.0.1:{port}", "HostKey": keys / "host", "AuthorizedKeysFile": keys / "user.pub",
        "PidFile": "none", "UsePAM": "no", "StrictModes": "no", "PasswordAuthentication": "no",
        "KbdInteractiveAuthentication": "no", "PermitUserRC": "no", "SetEnv": f"HOME={far}"}))
    (keys / "ssh_config").write_text(options({
        "HostName": "127.0.0.1", "Port": port, "IdentityFile": keys / "user", "IdentitiesOnly": "yes",
        "IdentityAgent": "none", "UserKnownHostsFile": keys / "known", "GlobalKnownHostsFile": "/dev/null",
        "StrictHostKeyChecking": "yes"}))
    (path / "ssh").write_text(f'#!/bin/sh\nexec /usr/bin/ssh -F {keys}/ssh_config "$@"\n')
    (path / "ssh").chmod(0o700)
    with box.child("sshd", SSHD, "-D", "-e", "-f", str(keys / "sshd_config")) as (sshd, _):
        def answers():
            home = box.run(str(path / "ssh"), TARGET, 'printf %s "$HOME"')
            # Anything else would lead the viewer to the user's own board.
            require(home.stdout == os.fsencode(far), f"sshd: {home.stdout} {home.stderr.decode(errors='replace')}")

        until("sshd answers", sshd, answers)

        def sessions(parent=sshd.pid):
            """The processes that `sshd` has for its connections, but not the commands that they run."""
            found = Path(f"/proc/{parent}/task/{parent}/children").read_text().split()
            own = [int(pid) for pid in found if Path(f"/proc/{pid}/comm").read_text().startswith("sshd")]
            return [*own, *(pid for session in own for pid in sessions(session))]

        try:
            yield far, path, dict(client=lambda: client(box.home), server=sessions)
        finally:
            for session in sessions():
                os.kill(session, signal.SIGKILL)


def chart(path):
    from PIL import Image, ImageDraw
    image = Image.new("RGB", (900, 480), (24, 24, 24))
    draw = ImageDraw.Draw(image)
    for i, (before, after) in enumerate(((300, 120), (340, 150), (280, 110), (360, 140))):
        x = 90 + i * 200
        draw.rectangle((x, 430 - before, x + 60, 430), fill=(120, 120, 120))
        draw.rectangle((x + 70, 430 - after, x + 130, 430), fill=BAR)
    image.save(path)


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
        record(args, journey, "the work panel on private X11", dict(ok=False, cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
