#!/usr/bin/env python3
"""Prove that the viewer alone serves a host: agents' prompts and reads through the `easl` CLI, what the user sees,
sizes as it draws them, and the Prompt dock. On private X11, easld and zmx; requires bun. Record PNGs and receipt.json."""

import argparse
from contextlib import ExitStack, suppress
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import time

sys.dont_write_bytecode = True

from PIL import Image

from prove_m14_x11 import FAKE_SSH, TARGET
from prove_x11 import (
    SIGNALS, THEME, Window, dock_span, interrupts, isolate, load_factor, owned_terminal_board, prompt_dock_top, quiet, record, require, rpc, sha256,
    software_display, until,
)

REPO = Path(__file__).resolve().parents[3]
CLI, HOOK = REPO / "cli/easl.ts", REPO / "extensions/agent-hooks/hook.ts"
MARKS = REPO / "Vendor/libghostty-spm/Sources/GhosttyTerminal/Resources/Ghostty/shell-integration/bash/ghostty.bash"
SERVES = {"agent.prompt", "agent.read", "view.get", "view.render", "view.snapshot", "text.measure"}
# The files of these agents are named after the program that they stand for: easld refuses a prompt to an agent that is
# behind another program.
AGENT = r'''
import json, os, re, subprocess, sys, tty

journal, hook = sys.argv[1], sys.argv[2:]
TOKEN = re.compile(rb"\x1b\[200~(?P<paste>.*?)\x1b\[201~|(?P<key>\x1b\[[0-9;?]*[A-Za-z~]|[^\x1b])", re.S)


def fire(event, **data):
    if not hook:
        return ""
    out = subprocess.run([*hook, event], input=json.dumps(dict(session_id="session-1", cwd=os.getcwd(), **data)).encode(),
                         capture_output=True).stdout
    return json.loads(out)["hookSpecificOutput"]["additionalContext"] if out else ""


def say(text):
    os.write(1, text.replace("\n", "\r\n").encode())


tty.setraw(0)
say("\x1b[?2004h" + os.path.basename(sys.argv[0]) + " is ready\n> ")
fire("SessionStart", source="startup")
buffer, draft, pasted, turns = b"", b"", False, 0
while chunk := os.read(0, 65536):
    buffer += chunk
    while match := TOKEN.match(buffer):
        buffer = buffer[match.end():]
        paste, key = match["paste"], match["key"]
        if paste is not None:
            draft, pasted = draft + paste, True
            say(paste.decode(errors="replace").replace("\r", "\n"))
        elif key == b"\r":
            turns += 1
            text = draft.decode(errors="replace").replace("\r", "\n")
            context = fire("UserPromptSubmit", prompt=text)
            with open(journal, "a") as out:
                out.write(json.dumps(dict(text=text, pasted=pasted, context=context)) + "\n")
            answer = f"Answer {turns}: {len(text.split())} words"
            say("\n" + answer + "\n> ")
            fire("Stop", last_assistant_message=answer)
            draft, pasted = b"", False
        elif key == b"\x15":
            draft, pasted = b"", False
            say("\r\x1b[K> ")
        elif key == b"\x7f":
            draft = draft[:-1]
        elif len(key) == 1 and key >= b" ":
            draft += key
            os.write(1, key)
'''


class Proof:
    def __init__(self, box, endpoint, board, bun, receipt, save):
        self.box, self.endpoint, self.board, self.bun, self.receipt, self.save = box, endpoint, board, bun, receipt, save
        self.env = dict(box.env, EASL_SOCKET=str(endpoint))

    def passed(self, name, **evidence):
        self.receipt["cases"][name] = json.loads(self.box.normalize(json.dumps(evidence)))
        self.save()

    def call(self, method, **params):
        return rpc(self.endpoint, method, **params)

    def start(self, *args):
        """An `easl` command as an agent runs it."""
        return subprocess.Popen((self.bun, CLI, *map(str, args)), cwd=self.box.cwd, env=self.env, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def easl(self, *args, fails=None):
        with self.start(*args) as command:
            try:
                out, error = command.communicate(timeout=20)
            except BaseException:
                command.kill()
                raise
        if fails:
            require(command.returncode == 1 and error.startswith(f"{fails}: "), f"easl {args[0]}: {error or out}")
            return error.strip()
        require(command.returncode == 0, f"easl {args[0]}: {error.strip()}")
        return json.loads(out)

    def agent(self, name, frame, *hook, board=None, title=None):
        """A terminal tile with an agent in it, and what it was asked."""
        journal, program = self.box.scratch / f"{title or name}.jsonl", self.box.scratch / f"{title or name}-bin/{name}"
        program.parent.mkdir()
        program.write_text(f"#!{sys.executable}\n{AGENT}")
        program.chmod(0o700)
        id = self.call("object.create", board=board or self.board, type="terminal", frame=dict(zip("xywh", frame)),
                       overlap="allow", props=dict(title=title or name, cwd=str(self.box.cwd),
                                                   command=[str(program), str(journal), *map(str, hook)]))["object"]["id"]
        return id, lambda: [json.loads(line) for line in journal.read_text().splitlines()] if journal.exists() else []

    def object(self, id):
        return self.call("object.get", board=self.board, id=id)["object"]

    def clients(self):
        return self.call("client.list")["clients"]

    def wait(self, label, probe, timeout=10):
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

    def click(self, id):
        """Click the middle of a tile, where the viewer says that it shows it."""
        view, frame = self.call("view.get", board=self.board)["viewport"], self.object(id)["frame"]
        x, y = ((frame[at] + frame[side] / 2 - view["rect"][at]) * view["zoom"] for at, side in (("x", "w"), ("y", "h")))
        self.window.xdo("mousemove", "--window", self.window.id, round(x), round(y), "click", 1)

    def key(self, *keys):
        self.window.xdo("key", "--delay", 45, *keys)

    def type(self, text):
        self.window.xdo("type", "--clearmodifiers", text)

    def view(self, **expected):
        def check():
            view = self.call("view.get", board=self.board)
            require(all(view.get(key) == value for key, value in expected.items()), f"wanted {expected}, the user sees {view}")
            return view
        return self.wait(f"view.get {expected}", check)

    def asked(self, journal, count):
        def check():
            require(len(prompts := journal()) == count, f"expected {count} prompts, got {prompts}")
            return prompts[-1]
        return self.wait(f"prompt {count}", check)

    def attached(self, label, boards, count=1):
        def check():
            clients = self.clients()
            require(len(clients) == count * len(boards) and {b for c in clients for b in c["boards"]} == set(boards),
                    f"{label}: {clients}")
            return clients
        return self.wait(label, check, 20)


def prompts(proof, toy, claude):
    """An agent prompts one that takes typed text only, and one with easl's hooks, and reads their answers."""
    (id, journal), (hooked, hooked_journal) = toy, claude
    text = "Review the parser.\nThen say what is slow."
    sent = proof.easl("agent.prompt", "--target", id, "--text", text)
    got = proof.asked(journal, 1)
    require((got["text"], got["pasted"]) == (text, True), f"the agent got {got}")
    answer = proof.wait("answer read", lambda: answered(proof, id, 1))
    require("is ready" not in answer["text"], "what stood there before the prompt was read as its answer")
    whole = proof.easl("agent.read", "--target", id, "--lines", 50)
    require("toy is ready" in whole["text"] and whole["agent"]["tile"] == id, f"the screen reads {whole}")

    proof.wait("hooks report", lambda: require(proof.object(hooked)["props"]["lifecycle"]["state"] == "idle", "not idle"))
    proof.easl("agent.prompt", "--target", hooked, "--text", "Count to three.")
    done = proof.easl("agent.wait", "--target", hooked, "--until", "done", "--timeoutMs", 9000)
    require(proof.asked(hooked_journal, 1)["text"] == "Count to three.", "the agent with hooks got another prompt")
    final = proof.easl("agent.read", "--target", hooked, "--final")
    require(final["text"] == "Answer 1: 3 words", f"final answer {final}")
    proof.passed("prompt_and_read", prompt=sent, read=whole, waited=done, final=final)


def typing(proof, id, journal, before):
    """A prompt never lands in what the user is writing."""
    proof.click(id)
    proof.view(focused=id)
    proof.type("half a thou")
    started = time.monotonic()
    refused = proof.easl("agent.prompt", "--target", id, "--text", "Interrupt.", fails="conflict")
    waited = time.monotonic() - started
    require(len(journal()) == before, "a prompt was typed into the user's line")
    proof.shot("typing-refuses-a-prompt")
    proof.key("ctrl+u")
    # It waits for the pause by itself.
    proof.easl("agent.prompt", "--target", id, "--text", "Now.")
    require(proof.asked(journal, before + 1)["text"] == "Now.", "the prompt mixed with the user's line")
    proof.key("ctrl+shift+Escape")
    proof.view(focused=None)
    proof.passed("typing_guard", refused=refused, waited_s=round(waited, 1))


def write_line(proof, id):
    """Leave a line in a terminal that is not sent."""
    def takes_keys():
        if proof.call("view.get", board=proof.board).get("focused") != id:
            # Back on its board, a terminal takes the keys only once it is attached again.
            proof.click(id)
            raise AssertionError("the terminal has no keys")

    proof.wait("the terminal takes the keys", takes_keys)
    proof.type("rm -r build")


def unsent(proof, id, journal, daemon):
    """A line that the user left holds prompts behind another tab too, and none comes late once its sender was refused."""
    before = len(journal())
    write_line(proof, id)
    proof.key("ctrl+shift+Escape", "ctrl+2")
    proof.view(visible=False)
    refused = proof.easl("agent.prompt", "--target", id, "--text", "Interrupt.", fails="conflict")
    require(len(journal()) == before, "a prompt from behind another tab was typed into the user's line")
    proof.key("ctrl+1")
    proof.view(visible=True)
    write_line(proof, id)
    with proof.start("agent.prompt", "--target", id, "--text", "Too late.") as command:
        # Time to reach the viewer, which holds it back.
        time.sleep(3)
        require(command.poll() is None, "the prompt did not wait for the user's line")
        daemon.send_signal(signal.SIGSTOP)
        try:
            proof.key("ctrl+u")
            time.sleep(8)
            require(len(journal()) == before, "a prompt was typed for a host that is away")
        finally:
            daemon.send_signal(signal.SIGCONT)
        out, late = command.communicate(timeout=20)
        require(command.returncode == 1, f"the prompt is said to be typed: {out}")
    proof.wait("the host is back", lambda: require(alive(proof.endpoint), "easld does not answer"))
    require(len(journal()) == before, "a prompt was typed after its sender was refused")
    proof.passed("unsent_line", behind_a_tab=refused, host_away=late.strip())


def elsewhere(proof, name, id, journal, board):
    """A terminal that no tile on the screen shows: off the canvas, or on a tab in the background."""
    text = f"Work\non {name}."
    proof.easl("agent.prompt", "--target", id, "--text", text)
    got = proof.asked(journal, 1)
    require((got["text"], got["pasted"]) == (text, True), f"{name} got {got}")
    read = proof.wait(f"{name} answer", lambda: answered(proof, id, 1))
    proof.passed(name, board=board, prompt=got, read=read["text"])


def sizes(proof, serves):
    items = [dict(kind="text", text="A label\nof two lines"), dict(kind="note", text="# Title\n\nBody text.", width=280)]
    measured = proof.call("text.measure", board=proof.board, items=items)
    require("approximate" not in measured and all(size["w"] > 0 and size["h"] > 0 for size in measured["sizes"]),
            f"text.measure answered {measured}")
    page = None
    if "object.measure" in serves:
        page = proof.easl("object.measure", "--type", "html", "--width", 400, "--json",
                          json.dumps(dict(type="html", width=400, props=dict(
                              html="<style>body{margin:0}</style><div style='height:731px'></div>"))))
        require("approximate" not in page and page["w"] == 400 and 731 <= page["h"] <= 731 + 60, f"object.measure answered {page}")
    proof.passed("sizes", text=measured, page=page)


def pictures(proof, serves, note, *, far=6000):
    """`easl render` of a page that no window shows. The user sees nothing of it: their view, selection and keys stay."""
    if "object.measure" not in serves:
        return
    card = proof.call("object.create", board=proof.board, type="html", frame=dict(x=far, y=0, w=402, h=228), props=dict(
        title="Card <1>", html="<style>body{padding:0}div{height:100px}</style><div style='background:#f00'></div>"
        "<div style='background:#00f'></div><div style='background:#0f0'></div>"))["object"]["id"]
    proof.click(note)
    before = proof.view(selection=[note])

    def render(name, target, *args, **expected):
        out = proof.box.out / f"render-{name}.png"
        reply = proof.easl("render", target, "--board", proof.board, "--out", out, "--timeoutMs", 45000, *args)
        with Image.open(out) as file:
            image = file.convert("RGB")
        require(reply["path"] == str(out) and image.size == (reply["width"], reply["height"]), f"render {name}: {reply}")
        states = {drawn["id"]: drawn["state"] for drawn in reply["objects"]}
        require(states == expected["states"], f"render {name} says {reply['objects']}")
        for (x, y), color in expected["pixels"].items():
            require(all(abs(a - b) <= 2 for a, b in zip(image.getpixel((x, y)), color)),
                    f"render {name} at {x}, {y}: {image.getpixel((x, y))}, not {color}")
        return reply

    red, green, blue, header = (255, 0, 0), (0, 255, 0), (0, 0, 255), THEME["header"]
    # The page starts under the edge and the header, and its tile holds the first two of the three bands.
    one = render("card", card, states={card: "rendered"},
                 pixels={(200, 4): header, (4, 30): red, (380, 125): red, (200, 129): blue, (200, 225): blue})
    drawn, = one["objects"]
    require((one["width"], one["height"], drawn["overflow"]) == (402, 228, {"x": 0, "y": 100}), f"{one}")
    whole = render("whole", card, "--full", "--scale", 2, states={card: "rendered"},
                   pixels={(8, 60): red, (400, 452): blue, (400, 652): green})
    require((whole["width"], whole["height"], whole["scale"]) == (804, 656, 2), f"{whole}")
    beside = proof.call("object.create", board=proof.board, type="terminal", frame=dict(x=far + 420, y=0, w=300, h=228),
                        overlap="allow", props=dict(title="Beside", command=["/bin/sh"]))["object"]["id"]
    both = render("both", f"{far},0,720,228", states={card: "rendered", beside: "rendered"},
                  pixels={(200, 60): red, (500, 4): header})
    after = proof.view(selection=[note])
    require(before == after, f"a render changed what the user sees: {before}, then {after}")
    for id in (card, beside):
        proof.call("object.delete", board=proof.board, id=id)
    proof.passed("pictures", card=one, whole=whole, both=both)


def picture(proof, name, serves, board):
    """The same of a page on `board`, whose tab may be in the background."""
    if "object.measure" not in serves:
        return
    card = proof.call("object.create", board=board, type="html", frame=dict(x=3000, y=0, w=202, h=128),
                      props=dict(title="Behind", html="<style>body{padding:0}</style><div style='height:100px;background:#0f0'></div>"))["object"]["id"]
    before, out = proof.view(visible=True), proof.box.out / f"render-{name}.png"
    reply = proof.easl("render", card, "--board", board, "--out", out, "--timeoutMs", 45000)
    with Image.open(out) as file:
        pixel = file.convert("RGB").getpixel((100, 100))
    require(reply["objects"][0]["state"] == "rendered" and pixel == (0, 255, 0), f"{pixel}: {reply}")
    require(proof.view(visible=True) == before, f"the render {name} changed what the user sees")
    proof.passed(f"picture_{name}", reply=reply)


def dock(proof, note, claude, toy):
    """The user's own prompt, with a tile mentioned: to the agent they typed to last, and to one picked in the dock."""
    for name, id, journal in (("claude", *claude), ("toy", *toy)):
        hooks, before = name == "claude", len(journal())
        if hooks:
            proof.click(id)
            proof.view(focused=id)
            proof.key("ctrl+shift+Escape")
        proof.click(note)
        proof.view(selection=[note])
        proof.key("ctrl+shift+m")
        proof.key("ctrl+i")
        proof.view(promptTarget=claude[0])
        if not hooks:
            quiet(proof.window.process)
            image = proof.window.capture()
            footer = next(y for y in range(image.height - 2, 0, -1) if image.getpixel((2, y)) != image.getpixel((2, image.height - 2)))
            # The target is at the left of the Prompt's first line. The next terminal takes its place.
            top = prompt_dock_top(image, footer)
            proof.window.xdo("mousemove", "--window", proof.window.id, dock_span(image.width)[0] + 60, top + 17, "click", 1)
            quiet(proof.window.process)
            proof.shot("dock-targets")
            proof.key("Down", "Return")
            proof.view(promptTarget=id)
        proof.type(f"Read this, {name}")
        proof.shot(f"dock-{name}-ready")
        proof.key("ctrl+Return")
        got = proof.asked(journal, before + 1)
        proof.shot(f"dock-{name}-sent")
        context = got["context"] if hooks else got["text"]
        require(f"Read this, {name}" in got["text"] and "<canvas-mentions" in context and "Blue whale" in context,
                f"the prompt from the dock reached {name} as {got}")
        require(not hooks or "<canvas-mentions" not in got["text"], f"the mention was typed as well: {got}")
        require(not proof.call("tray.list", board=proof.board)["mentions"], "the sent mention stays in the tray")
        proof.key("Escape", "Escape")
        proof.passed(f"dock_{name}", prompt=got)


def idle(proof):
    """What the link costs while nothing happens: easld sends nothing, so no thread that works for it wakes."""
    quiet(proof.window.process)
    tasks = Path(f"/proc/{proof.window.process.pid}/task")

    def switches():
        """How often each thread has waited but the terminals', which hear the size of their sessions every few seconds,
        and the one that waits for their files and all others."""
        counts = {}
        for task in tasks.iterdir():
            # One can end meanwhile.
            with suppress(FileNotFoundError, ProcessLookupError):
                if (task / "comm").read_text().strip() not in ("easl-terminal", "async-io"):
                    counts[task.name] = int((task / "status").read_text().split("voluntary_ctxt_switches:")[1].split()[0])
        return counts

    def sample():
        before = switches()
        time.sleep(2)
        # GPUI's own thread polls X11 on a display without a dot clock.
        return sum(count - before.get(name, 0) for name, count in switches().items()
                   if name != str(proof.window.process.pid))

    woken = min(sample() for _ in range(3))
    require(woken <= 4 * load_factor(), f"the idle viewer's other threads woke {woken} times in 2 s")
    proof.passed("idle", other_threads_woken_in_2s=woken)


def over_ssh(proof, display, viewer, env, toy):
    """The same host behind SSH: the viewer has no path of its own to the board's socket or to the terminal."""
    box, (id, journal) = proof.box, toy
    remote, calls, ssh = box.scratch / "remote", box.scratch / "ssh-calls", box.scratch / "ssh-bin/ssh"
    (remote / ".local/state/easl").mkdir(parents=True)
    (remote / ".local/state/easl/easl.sock").symlink_to(proof.endpoint)
    ssh.parent.mkdir()
    ssh.write_text(FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
    ssh.chmod(0o700)
    env = dict(env, PATH=f"{ssh.parent}{os.pathsep}{env['PATH']}")
    before = len(journal())
    with box.child("ssh-viewer", viewer, "--ssh", TARGET, "--board", proof.board, "--no-recent", env=env) as (proc, _):
        proof.window = Window(box, display, proc)
        client, = proof.attached("attached over ssh", [proof.board])
        proof.easl("agent.prompt", "--target", id, "--text", "Over\nSSH.")
        got = proof.asked(journal, before + 1)
        require((got["text"], got["pasted"]) == ("Over\nSSH.", True), f"over ssh the agent got {got}")
        read = proof.wait("answer over ssh", lambda: answered(proof, id, before + 1))
        proof.view(visible=True)
        proof.shot("over-ssh")
        picture(proof, "over_ssh", client["serves"], proof.board)
        proof.window.quit()
    proof.passed("over_ssh", prompt=got, read=read["text"], ssh_calls=len(calls.read_text().splitlines()))


def blocks(proof, integration):
    """What each command printed that a shell with Ghostty's marks has finished."""
    start = proof.box.scratch / "bashrc"
    start.write_text(f"PS1='shop\\n$ '\n. {shlex.quote(str(integration))}\n")
    id = proof.call("object.create", board=proof.board, type="terminal", frame=dict(x=0, y=560, w=460, h=250), overlap="allow",
                    props=dict(title="bash", cwd=str(proof.box.cwd), command=["bash", "--rcfile", str(start), "-i"]))["object"]["id"]
    proof.wait("a prompt", lambda: require("$" in proof.easl("agent.read", "--target", id)["text"], "no prompt"))
    proof.easl("agent.read", "--target", id, "--block", "last", fails="unavailable")

    def block(back, command, exit, text):
        def check():
            read = proof.easl("agent.read", "--target", id, "--block", back)
            ran = read["command"]
            require((ran["command"], ran["exit"], read["text"]) == (command, exit, text), f"block {back} is {read}")
            return read
        return proof.wait(f"block {back}", check)

    proof.easl("agent.prompt", "--target", id, "--text", "seq 3; false")
    failed = block("last", "seq 3; false", 1, "1\n2\n3")
    proof.easl("agent.prompt", "--target", id, "--text", "seq 60")
    long = block(-1, "seq 60", 0, "\n".join(map(str, range(1, 61))))
    block(-2, "seq 3; false", 1, "1\n2\n3")
    short = proof.easl("agent.read", "--target", id, "--block", "last", "--lines", 2)
    require((short["text"], short["lines"], short["truncated"]) == ("59\n60", 2, True), f"{short}")
    proof.easl("agent.read", "--target", id, "--block", -3, fails="not_found")
    proof.call("object.delete", board=proof.board, id=id)
    proof.passed("blocks", failed=failed["command"], long=long["command"])


def answered(proof, id, turn):
    read = proof.easl("agent.read", "--target", id, "--since", "prompt")
    require(f"Answer {turn}: " in read["text"], f"read {read}")
    return read


def journey(box, viewer, easld, receipt, save, *, zmx, bun):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, second = box.home / "desktop-config", box.scratch / "second"
    config.mkdir()
    second.mkdir()
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, _ = host
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{zmx.parent}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        # The board's own shell ignores the command that a tile runs.
        (box.home / "proof-shell").write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
        proof = Proof(box, endpoint, board, bun, receipt, save)
        other = proof.call("board.open", root=str(second))["board"]
        box.identities[other] = "<second-board>"
        toy = proof.agent("toy", (0, 0, 460, 250))
        claude = proof.agent("claude", (0, 280, 460, 250), bun, HOOK, "claude")
        note = proof.call("object.create", board=board, type="note", frame=dict(x=490, y=0, w=280, h=140),
                          props=dict(markdown="Blue whale"))["object"]["id"]
        away = proof.agent("toy", (0, 0, 460, 250), board=other, title="away")
        missing = proof.easl("agent.prompt", "--target", toy[0], "--text", "Nobody there.", fails="unavailable")

        stack.callback(no_browsers, box)
        link = ("--socket", endpoint, "--board", board, "--no-recent")
        with box.child("viewer", viewer, *link, env=env) as (proc, log):
            proof.window = Window(box, display, proc)
            until("live board ready", proc, lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
            first, = proof.attached("the viewer is the host's one client", [board])
            require(SERVES <= set(first["serves"]) and first["identity"] == (config / "client-id").read_text().strip(),
                    f"attached as {first}")
            require((config / "client-id").stat().st_mode & 0o777 == 0o600, "others can read this app's identity")
            proof.passed("attached", client=first, without_a_client=missing)
            proof.view(board=board, visible=True, appearance="dark", selection=[])
            prompts(proof, toy, claude)
            proof.shot("prompted")
            blocks(proof, MARKS)
            typing(proof, *toy, 1)
            sizes(proof, first["serves"])
            pictures(proof, first["serves"], note)
            dock(proof, note, claude, toy)

            far = proof.agent("toy", (9000, 0, 460, 250), title="far")
            elsewhere(proof, "off_the_canvas", *far, board)

            proof.key("ctrl+shift+o")
            proof.type(second.name)
            quiet(proc)
            proof.shot("switcher")
            proof.key("Return")
            both = proof.attached("both tabs are served", [board, other])
            require({client["identity"] for client in both} == {first["identity"]}, f"two identities: {both}")
            proof.wait("second board is shown", lambda: require(
                proof.call("view.get", board=other)["visible"] and not proof.call("view.get", board=board)["visible"],
                "the second tab is not in front"))
            proof.key("ctrl+1")
            proof.view(visible=True)
            elsewhere(proof, "background_tab", *away, other)
            picture(proof, "background_tab", first["serves"], other)
            idle(proof)

            # A second window of the same user is another client: calls for the first must not reach it by its name.
            with box.child("second-viewer", viewer, *link, env=env) as (guest, _):
                clients = proof.wait("second viewer attached", lambda: (
                    clients := proof.clients(), require(len(clients) == 3, f"{clients}"))[0], 20)
                identities = {client["identity"] for client in clients}
                require(len(identities) == 2 and first["identity"] in identities, f"identities {identities}")
                require((config / "client-id").read_text().strip() == first["identity"], "the second viewer took the identity")
                box.stop(guest)
            proof.attached("the first viewer stays", [board, other])
            proof.passed("second_viewer", identities=len(identities))

            unsent(proof, *toy, daemon)

            # easld is replaced, as by an update. The terminals run on. A prompt that waits then is lost with it.
            count = len(toy[1]())
            write_line(proof, toy[0])
            with proof.start("agent.prompt", "--target", toy[0], "--text", "Lost.") as lost:
                time.sleep(3)
                require(lost.poll() is None, "the prompt did not wait for the user's line")
                box.stop(daemon)
                lost.communicate(timeout=20)
                require(lost.returncode == 1, "the prompt is said to be typed")
            proof.wait("the host is gone", lambda: require(not alive(endpoint), "easld still answers"))
            daemon_env = dict(box.env, ZMX_DIR=str(namespace), EASL_HOME=str(box.home), SHELL="/bin/sh")
            stack.enter_context(box.child("replaced-easld", easld, "--home", box.home, "--socket", endpoint,
                                          "--own-terminals", "--zmx", zmx, env=daemon_env))
            again = proof.wait("attached to the new easld", lambda: attached_as(proof, first["identity"], board), 60)
            # The line stands on in the terminal, which took no keys meanwhile.
            proof.easl("agent.prompt", "--target", toy[0], "--text", "Interrupt.", fails="conflict")
            require(len(toy[1]()) == count, "a prompt was typed into the line from before the restart")
            proof.click(toy[0])
            proof.view(focused=toy[0])
            proof.key("ctrl+u", "ctrl+shift+Escape")
            sent = proof.wait("prompt after the restart", lambda: prompt_after(proof, toy[0]), 20)
            require(proof.asked(toy[1], count + 1)["text"] == "Still there?", "the prompt after the restart is lost")
            proof.passed("host_restarted", clients=again, prompt=sent)
            proof.shot("host-restarted")
            proof.window.quit()
        over_ssh(proof, display, viewer, env, toy)


def no_browsers(box):
    """The browser that measured a page removes its files itself once the viewer is gone."""
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline and any(box.scratch.glob("easl-web-*")):
        time.sleep(.05)


def alive(endpoint):
    try:
        rpc(endpoint, "client.list")
    except (OSError, AssertionError, ValueError):
        return False
    return True


def attached_as(proof, identity, board):
    require(alive(proof.endpoint), "easld is not back")
    clients = proof.clients()
    require(any(client["identity"] == identity and board in client["boards"] for client in clients), f"clients {clients}")
    return clients


def prompt_after(proof, id):
    with proof.start("agent.prompt", "--target", id, "--text", "Still there?") as command:
        out, error = command.communicate(timeout=20)
    require(command.returncode == 0, error.strip())
    return json.loads(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--bun", type=Path, default=shutil.which("bun"), help="runs the easl CLI and the agent hooks")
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
               "The viewer serves its host", dict(ok=False, frames=[], cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
