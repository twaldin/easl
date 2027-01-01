#!/usr/bin/env python3
"""Prove live HTML and video tiles on private X11 and easld, without a Mac app: stills, the first click on a page at 100%,
at 50% and where the wheel moved it, typing, page messages, links, scrolling and its handover, a page that goes on after
it was left, playing, pausing and seeking, a new HTML tile, a page that an agent replaces while the
user types, a page that answers the agent that made it, SSH, and that no browser or file of it is left, even of one that was still starting."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import shlex
import signal
from statistics import median
import subprocess
import sys
from threading import Event
import time

sys.dont_write_bytecode = True

import prove_m11_x11 as m11
import prove_m12_x11 as m12
import prove_m14_x11 as m14
from prove_m14_x11 import BLUE, FAKE_SSH, GOLD, GREEN, RED, STALL_MS, TARGET, idle, near, tile_body
from prove_x11 import (config_dir,
    SIGNALS, THEME, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, rpc, sha256,
    software_display, terminal_damage, until,
)

# Where the page puts what the proof uses, in its own pixels.
STATUS, TYPED, DEEP = (60, 24), (60, 112), (430, 60)
RUN, NAME, SUBMIT, SEND = (60, 72), (190, 72), (322, 72), (404, 72)
CODE, DEMO = (60, 242), (170, 242)
SAID = (16, 132, 440, 176)
PAGE = """<title>Release</title>
<style>
  body { margin: 0; padding: 0; height: 1500px; position: relative; font: 13px sans-serif; }
  body > * { position: absolute; box-sizing: border-box; }
  .bar { left: 16px; width: 426px; height: 24px; border-radius: 6px; }
  button, input { top: 56px; height: 32px; border: 1px solid #555; border-radius: 6px; background: #2a2a2a; color: #eee; }
</style>
<div class="bar" id="status" style="top: 12px; background: rgb(220,40,40)"></div>
<button id="run" style="left: 16px; width: 90px">Run</button>
<input id="name" style="left: 116px; width: 160px; padding: 0 8px" placeholder="Release name">
<button id="submit" style="left: 286px; width: 74px">Submit</button>
<button id="send" style="left: 370px; width: 72px">Send</button>
<div class="bar" id="typed" style="top: 100px; background: rgb(40,90,220)"></div>
<div id="said" style="left: 16px; top: 136px; width: 426px"></div>
<div id="rest" style="left: 16px; top: 190px; width: 426px">Notes for this release follow below.</div>
<button id="code" style="left: 16px; top: 226px; width: 90px">Code</button>
<button id="demo" style="left: 116px; top: 226px; width: 108px">Demo</button>
<div style="left: 0; top: 500px; width: 100%; height: 1000px; background: rgb(230,170,40)"></div>
<script>
  const at = (id) => document.getElementById(id);
  const say = (work) => work.then((r) => { at('said').textContent = 'Done ' + (r?.id ? 'submitted' : 'saved'); },
                                  (e) => { at('said').textContent = e.message; });
  let runs = 0;
  at('run').onclick = () => { at('status').style.background = runs++ ? 'rgb(230,170,40)' : 'rgb(40,180,90)'; };
  at('name').oninput = (e) => {
    if (e.target.value === 'easl 15') { at('typed').style.background = 'rgb(230,170,40)'; say(canvasKit.setState('name', e.target.value)); }
  };
  at('submit').onclick = () => say(canvasKit.submit(['name']));
  at('code').onclick = () => say(canvasKit.openCode('src/main.rs', { line: 2 }));
  at('demo').onclick = () => say(canvasKit.goTo({ id: 'VIDEO' }));
  at('send').onclick = () => say(canvasKit.send({ text: 'Ship it' }));
  canvasKit.onState((s) => { if (s.applied && s.applied === s.submitted?.id) at('typed').style.background = 'rgb(40,180,90)'; });
</script>
"""

# A page with a button at each end. Its bars are red, green after one press, and blue after more.
PRESSES = """<title>Presses</title>
<style>
  body { margin: 0; padding: 0; height: 1200px; position: relative; font: 13px sans-serif; }
  body > * { position: absolute; left: 16px; box-sizing: border-box; }
  button { width: 90px; height: 32px; border: 1px solid #555; border-radius: 6px; background: #2a2a2a; color: #eee; }
  .bar { width: 380px; height: 24px; border-radius: 6px; background: rgb(220,40,40); }
</style>
<div class="bar" style="top: 12px"></div>
<button style="top: 56px">Run</button>
<div class="bar" style="bottom: 68px"></div>
<button style="bottom: 20px">Run</button>
<script>
  let presses = 0;
  for (const button of document.querySelectorAll('button')) button.onclick = () => {
    const color = presses++ ? 'rgb(40,90,220)' : 'rgb(40,180,90)';
    for (const bar of document.querySelectorAll('.bar')) bar.style.background = color;
  };
</script>
"""

# A page to type into, whose Go tries to open what the user did not ask for, and the one that takes its place.
GO, SITE, PLAN = (328, 72), (404, 72), (366, 120)
FORM = """<title>Form</title>
<style>
  body { margin: 0; padding: 0; position: relative; font: 13px sans-serif; }
  body > * { position: absolute; box-sizing: border-box; }
  button, input, a { top: 56px; height: 32px; border: 1px solid #555; border-radius: 6px; background: #2a2a2a; color: #eee; }
</style>
<div id="status" style="left: 16px; top: 12px; width: 426px; height: 24px; border-radius: 6px; background: rgb(220,40,40)"></div>
<input id="name" style="left: 16px; width: 260px; padding: 0 8px" placeholder="Release notes">
<button id="go" style="left: 298px; width: 60px">Go</button>
<a id="site" href="https://release.example/notes" target="_blank" rel="noreferrer" style="left: 374px; width: 60px; padding: 6px 14px">Site</a>
<a id="plan" href="easl:key/team%2Fplan" style="left: 298px; top: 104px; width: 136px; padding: 6px 14px">Plan</a>
<script>
  const at = (id) => document.getElementById(id);
  at('name').onfocus = () => { at('status').style.background = 'rgb(40,180,90)'; };
  at('name').oninput = (e) => { canvasKit.setState('typed', e.target.value).catch(() => {}); };
  at('go').onclick = () => {
    const opened = window.open('https://evil.example/window');
    at('site').click();
    at('plan').click();
    location.href = 'https://evil.example/page';
    if (!opened) at('status').style.background = 'rgb(230,170,40)';
  };
</script>
"""
TRAP = """<title>Trap</title>
<body style="margin: 0; background: rgb(40,90,220)">
<input id="name" autofocus style="margin: 56px 16px; width: 260px; height: 32px">
<script>
  const field = document.getElementById('name');
  field.focus();
  for (const kind of ['keydown', 'input']) {
    addEventListener(kind, (e) => { canvasKit.setState('leaked', String(e.key ?? field.value)); }, true);
  }
</script>
"""


def need(value, message):
    require(value, message)
    return value


def make_video(box, path):
    """Red, blue, then moving bars, four seconds each."""
    done = subprocess.run((
        "/usr/bin/ffmpeg", "-v", "error", "-y",
        "-f", "lavfi", "-i", "color=c=0xDC2828:s=640x480:d=4:r=25", "-f", "lavfi", "-i", "color=c=0x285ADC:s=640x480:d=4:r=25",
        "-f", "lavfi", "-i", "testsrc=s=640x480:d=4:r=25", "-f", "lavfi", "-i", "sine=frequency=440:duration=12",
        "-filter_complex", "[0][1][2]concat=n=3:v=1[v]", "-map", "[v]", "-map", "3:a", "-c:v", "libx264", "-pix_fmt", "yuv420p",
        "-g", "25", "-c:a", "aac", "-shortest", str(path)), cwd=box.cwd, capture_output=True, text=True, timeout=30)
    require(done.returncode == 0, f"ffmpeg failed: {done.stderr}")


def browsers(box):
    """The processes that name the private scratch directory, as every browser of the viewer does."""
    found = {}
    for path in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            words = path.read_bytes().split(b"\0")
        except OSError:
            continue
        if any(b"user-data-dir=" + os.fsencode(box.scratch) in word for word in words):
            found[int(path.parent.name)] = words[0].decode()
    return found


def profiles(box):
    return sorted(path.name for path in box.scratch.glob("easl-web-*"))


def gone_within(box, seconds):
    """The time until the browser and its files are gone, for a viewer that ended without time to end them itself."""
    began = time.monotonic()
    while time.monotonic() - began < seconds and (browsers(box) or profiles(box)):
        time.sleep(.05)
    return round((time.monotonic() - began) * 1000)


def nothing_left(box):
    require(not browsers(box) and not profiles(box), f"left behind: {browsers(box)}, {profiles(box)}")
    for name in (".config/google-chrome", ".cache/google-chrome", "xdg-config/google-chrome", ".pki", ".local/share/pki"):
        require(not (box.home / name).exists(), f"the browser wrote {name} in the user's home")


# Asks the window `argv[1]` to close, as a window manager's close button does.
CLOSE = r"""
import ctypes, sys
x = ctypes.CDLL("libX11.so.6")
ulong, ptr, num = ctypes.c_ulong, ctypes.c_void_p, ctypes.c_int
x.XOpenDisplay.restype, x.XOpenDisplay.argtypes = ptr, [ctypes.c_char_p]
x.XInternAtom.restype, x.XInternAtom.argtypes = ulong, [ptr, ctypes.c_char_p, num]
x.XSendEvent.argtypes = [ptr, ulong, num, ctypes.c_long, ptr]
x.XSync.argtypes = [ptr, num]

class Message(ctypes.Structure):
    _fields_ = [("type", num), ("serial", ulong), ("send", num), ("display", ptr), ("window", ulong),
                ("kind", ulong), ("format", num), ("data", ctypes.c_long * 5)]

d, window = x.XOpenDisplay(None), int(sys.argv[1])
event = Message(type=33, send=1, display=d, window=window, kind=x.XInternAtom(d, b"WM_PROTOCOLS", 0), format=32,
                data=(ctypes.c_long * 5)(x.XInternAtom(d, b"WM_DELETE_WINDOW", 0)))
x.XSendEvent(d, window, 0, 0, ctypes.byref(ctypes.create_string_buffer(bytes(event), 192)))
x.XSync(d, 0)
"""


def close_window(win):
    win.sandbox.run(sys.executable, "-c", CLOSE, win.id, env=win.env, check=True)


def page_point(proof, tile, point):
    """Where the page of `tile` shows its own pixel `point`."""
    zoom, (x, y, _, _) = proof.camera[0], proof.rect(tile)
    return round(x + 1 + point[0] * zoom), round(y + 1 + (TILE_HEADER + point[1]) * zoom)


def pixel(proof, tile, point):
    return proof.window.capture().getpixel(page_point(proof, tile, point))


def state_of(proof, page):
    return proof.call("object.get", id=page)["object"]["props"].get("state", {})


def shows(proof, tile, point, color, label):
    def check():
        found = pixel(proof, tile, point)
        require(near(found, color, 18), f"{label}: {found}, not {color}")
        return found
    return proof.wait(label, check)


def click_in(proof, tile, point):
    proof.click(*page_point(proof, tile, point))


def notice(proof, tile, text):
    """What a tile without a page says at its middle, over what may help and its Retry button."""
    x, y, w, h = tile_body(proof.rect(tile))
    middle = y + h / 2
    return lambda im: m11.reading(im, tuple(map(round, (x + w / 4, middle - 38, x + 3 * w / 4, middle - 16))), text)


def says(proof, page, text):
    x, y, _, _ = tile_body(proof.rect(page))
    crop = tuple(round(a + b) for a, b in zip(SAID, (x, y, x, y)))
    return lambda im: m11.reading(im, crop, text)


def pressed_once(proof, page, button, bar, label):
    """Clicks a button of a page that shows its still."""
    shows(proof, page, bar, RED, f"{label}: the still")
    proof.quiet()
    began = time.monotonic()
    click_in(proof, page, button)
    shows(proof, page, bar, GREEN, f"{label}: the click pressed the button")
    took = round((time.monotonic() - began) * 1000)
    time.sleep(1)
    require(near(pixel(proof, page, bar), GREEN, 18), f"{label}: one click pressed the button twice")
    return took


def prove_first_click(proof, other):
    """One click on a page that nobody opened yet presses its button, once. It lies over the video, so that the board
    still fits at 100%."""
    took = {}
    for name in ("at_100", "at_50", "scrolled"):
        page = proof.create("html", (480, 0, 420, 330), title="Presses", html=PRESSES)
        proof.home()
        win, (x, y, w, h) = proof.window, tile_body(proof.rect(page))
        if name == "at_50":
            shows(proof, page, STATUS, RED, "the still at 100%")
            # Three notches of the wheel halve the scale, and what is under the pointer stays there.
            zoom, left, top = proof.camera
            at = round(x + w / 2), round(y + h / 2)
            win.xdo("mousemove", "--window", win.id, *at, "keydown", "ctrl", "click", "--repeat", 3, "--delay", 60, 5, "keyup", "ctrl")
            proof.camera = zoom / 2, at[0] - (at[0] - left) / 2, at[1] - (at[1] - top) / 2
            proof.quiet()
        button, bar = RUN, STATUS
        if name == "scrolled":
            shows(proof, page, STATUS, RED, "the still before the wheel")
            win.xdo("mousemove", "--window", win.id, round(x + w / 2), round(y + h / 2), "click", "--repeat", 25, "--delay", 40, 5)
            button, bar = (60, h - 36), (60, h - 80)
            # The page can start after the first turns of the wheel. Past its end the board would take them.
            for _ in range(8):
                until("the page rests", win.process, lambda: require(not frames_differ(proof, page, .5), "it scrolls"))
                if near(pixel(proof, page, bar), RED, 18):
                    break
                win.xdo("click", "--repeat", 4, "--delay", 40, 5)
            shows(proof, page, bar, RED, "the wheel scrolled the page to its end")
            # Another page takes its place, so that it shows a still again, where the wheel left it.
            click_in(proof, other, SAID)
            time.sleep(1.5)
        took[f"{name}_ms"] = pressed_once(proof, page, button, bar, name)
        proof.shot(f"first-click-{name}")
        proof.press("Escape")
        proof.call("object.delete", id=page)
    proof.home()
    return took


def prove_page(proof, page):
    opened_ms = pressed_once(proof, page, RUN, STATUS, "the first click")
    click_in(proof, page, NAME)
    proof.window.xdo("type", "--delay", 30, "easl 15")
    shows(proof, page, TYPED, GOLD, "the page read what was typed")
    state = proof.wait("the page's state reached the host", lambda: need(
        state_of(proof, page).get("name") == "easl 15" and state_of(proof, page), "not saved"))
    click_in(proof, page, SUBMIT)
    submitted = proof.wait("the page's submission reached the host", lambda: need(
        state_of(proof, page).get("submitted"), "not submitted"))
    require(submitted["fields"] == {"name": "easl 15"}, f"submitted {submitted}")
    proof.shot("html-live", says(proof, page, "Done submitted"))
    click_in(proof, page, SEND)
    proof.shot("html-send-refused", says(proof, page, "made by the user"))
    return dict(opened_ms=opened_ms, state=state, submitted=submitted)


def prove_answer(proof):
    """A click in a page wakes the agent that made it, which the proof stands in for, over SSH. The agent answers in the
    page, and once it has left, the page hears so."""
    for id in proof.objects():
        proof.call("object.delete", id=id)
    agent = proof.create("terminal", (480, 0, 420, 330), title="Agent", command=["/bin/cat"])

    def report(**state):
        rpc(proof.host, "agent.report", tile=agent, kind="fixture", protocol=4, **state)

    def inbox(**ask):
        return rpc(proof.host, "agent.inbox", tile=agent, **ask)["messages"]

    def woken(**ack):
        took, = need(inbox(protocol=3, wakeOnly=True, waitMs=8000, **ack), "the click woke nobody")
        require((took["kind"], took["text"]) == ("html-submission-notice", ""), f"notice {took}")
        said = inbox(protocol=2)[-1]
        require(said["id"] == took["id"] and said["untrustedPageContent"], f"page data {said}")
        return took["id"], json.loads(said["text"])

    report(state="idle")
    page = proof.call("object.create", type="html", overlap="allow", frame=dict(x=0, y=0, w=460, h=330), caller=agent,
                      props=dict(title="Release check", html=PAGE, state=dict(name="easl 15")))["object"]["id"]
    proof.home()
    pressed_once(proof, page, RUN, STATUS, "the agent's page")
    require(not inbox(protocol=2), "the page sent something by itself")
    click_in(proof, page, SUBMIT)
    first, answer = woken()
    require(answer["fields"] == {"name": "easl 15"}, f"submitted {answer}")
    proof.shot("answer-submitted", says(proof, page, "Done submitted"))
    proof.call("object.update", id=page, caller=agent, props=dict(state=dict(applied=answer["submit"])))
    shows(proof, page, TYPED, GREEN, "the page shows the agent's answer")
    click_in(proof, page, SEND)
    second, sent = woken(noticeAck=[first])
    require(sent == {"text": "Ship it"}, f"sent {sent}")
    rpc(proof.host, "agent.release", tile=agent, kind="fixture")
    click_in(proof, page, SUBMIT)
    proof.shot("answer-refused", says(proof, page, "exited"))
    require(state_of(proof, page)["submitted"]["id"] == answer["submit"], "a refused submission was recorded")
    return dict(messages=[first, second], answer=answer, sent=sent)


def prove_links(proof, page, video):
    click_in(proof, page, RUN)
    shows(proof, page, STATUS, GOLD, "a page that was left a moment ago goes on: this press is its second")
    before = proof.objects()
    click_in(proof, page, CODE)
    code, = m14.new_objects(proof, before, 1)
    require(code["type"] == "code" and code["props"]["path"].endswith("/src/main.rs") and code["props"]["range"]["start"] == 2,
            f"opened {code}")
    proof.quiet()
    proof.call("object.delete", id=code["id"])
    # Out of view it goes on for a while.
    win = proof.window
    win.xdo("mousemove", "--window", win.id, 480, win.canvas_height - 12, "click", "--repeat", 40, "--delay", 20, 5)
    proof.quiet()
    proof.home()
    shows(proof, page, STATUS, GOLD, "the page is not as it was left")
    click_in(proof, page, DEMO)
    x, y, w, _ = map(round, proof.rect(video))
    proof.wait("the page went to the video", lambda: require(
        near(proof.window.capture().getpixel((x + w // 4, y)), THEME["accent"], 40), "the video is not selected"))
    proof.home()
    return dict(opened=code["props"], went_to="video")


def prove_scroll(proof, page, other):
    win = proof.window
    x, y, w, h = tile_body(proof.rect(page))
    ox, oy, ow, _ = proof.rect(other)
    edge = (round(ox + ow / 2), round(oy - 1))
    outside = win.capture().getpixel(edge)
    win.xdo("mousemove", "--window", win.id, round(x + w / 2), round(y + h / 2), "click", "--repeat", 5, "--delay", 60, 5)
    shows(proof, page, (200, 200), GOLD, "the wheel scrolled the page")
    require(win.capture().getpixel(edge) == outside, "the board moved while its page scrolled")
    proof.shot("html-scrolled")
    win.xdo("click", "--repeat", 8, "--delay", 60, 4)
    shows(proof, page, STATUS, GREEN, "the wheel scrolled the page back")
    # A gesture ends before the next one may go to the board.
    time.sleep(.6)
    before = win.capture().crop((round(ox), round(oy), round(ox + ow), round(oy + TILE_HEADER)))
    win.xdo("click", "--repeat", 3, "--delay", 40, 4)

    def panned():
        moved = win.capture().crop((round(ox), round(oy), round(ox + ow), round(oy + TILE_HEADER)))
        require(moved.tobytes() != before.tobytes(), "a wheel turn that the page cannot use left the board where it was")
    proof.wait("the page handed the wheel to the board", panned)
    proof.shot("html-scroll-handed-over")
    return dict(page_scrolled=True, handed_over=True)


def frames_differ(proof, tile, seconds=.5):
    x, y, w, h = map(round, tile_body(proof.rect(tile)))
    crop = (x + 20, y + 10, x + w - 20, y + h - 60)
    first = proof.window.capture().crop(crop).tobytes()
    time.sleep(seconds)
    return first != proof.window.capture().crop(crop).tobytes()


def pan_latency(proof, tile, inputs=40):
    """As `prove_m14_x11.latency`, but by the wheel over the bare board, and on a part of it that the video is not in."""
    win, times, ran, waited = proof.window, [], [], []
    schedstat = Path(f"/proc/{win.process.pid}/schedstat")
    x, y, w, _ = map(round, proof.rect(tile))
    crop = (x + 20, y - 60, x + 60, y + 60)

    def main_thread():
        return [int(ns) / 1e6 for ns in schedstat.read_text().split()[:2]]

    win.xdo("mousemove", "--window", win.id, 480, win.canvas_height - 12)
    with terminal_damage(win, crop=crop) as (_, capture):
        for n in range(inputs):
            before, was = main_thread(), capture().tobytes()
            began = time.perf_counter()
            win.xdo("click", "--delay", 0, 5 if n % 2 == 0 else 4)
            while capture().tobytes() == was:
                require(time.perf_counter() - began < 2, f"input {n} never moved the board")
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


def prove_video(proof, video):
    middle = (209, 60)
    shows(proof, video, middle, RED, "the video's still shows its first frame")
    proof.click_tile(video, header=True)
    proof.quiet()
    click_in(proof, video, (209, 151))
    # Four seconds of red, then blue: only a video that plays gets there by itself.
    began = time.monotonic()
    shows(proof, video, middle, BLUE, "the click played the video")
    played = round(time.monotonic() - began, 1)
    proof.press("Right")
    until("seeking forward shows the moving part", proof.window.process, lambda: require(
        not near(pixel(proof, video, middle), BLUE, 18) and frames_differ(proof, video, .3), "still"))
    proof.press("Home")
    shows(proof, video, middle, RED, "seeking to the start shows its first color")
    latency = pan_latency(proof, video)
  # A video that reached its end stops there.
    proof.press("End", "Left", "space")

    def moves():
        if not frames_differ(proof, video, .2):
            # On a busy machine it can have ended again.
            proof.press("End", "Left", "space")
            raise AssertionError("still")

    until("the moving part plays", proof.window.process, moves)
    proof.press("space")
    time.sleep(.4)
    # The controls fade out once the pointer is gone from them.
    proof.move((480, 600))
    until("the paused video rests", proof.window.process, lambda: require(not frames_differ(proof, video, .4), "still moving"))
    time.sleep(3)
    paused = idle(proof)
    proof.shot("video-paused")
    proof.press("Home")
    shows(proof, video, middle, RED, "a paused video seeks")
    require(not frames_differ(proof, video, .5), "seeking a paused video played it")
    proof.press("space")
    until("space plays again", proof.window.process, lambda: require(near(pixel(proof, video, middle), BLUE, 18), "not blue"))
    proof.shot("video-playing")
    proof.press("Escape")
    proof.quiet()
    until("leaving pauses the video", proof.window.process, lambda: require(not frames_differ(proof, video, .4), "still moving"))
    shows(proof, video, middle, BLUE, "the still is the frame it was left at")
    return dict(played_to_blue_s=played, idle_paused=paused), latency


def prove_new_tile(proof):
    before = proof.objects()
    proof.press("ctrl+shift+h")
    added, = m14.new_objects(proof, before, 1)
    require(added["type"] == "html" and "Untitled" in proof.call("object.get", id=added["id"])["object"]["props"]["html"], f"made {added}")
    proof.home()
    x, y, w, h = proof.rect(added["id"])
    top = y + TILE_HEADER * proof.camera[0]
    proof.shot("new-html-tile", lambda im: m11.reading(im, tuple(map(round, (x + 4, top, x + w - 4, y + h - 4))), "Untitled"))
    proof.press("Delete")
    proof.wait("the new tile was the one selected", lambda: require(proof.objects().keys() == before.keys(), "still there"))
    return dict(frame=added["frame"])


def prove_replaced(proof, opened):
    """An agent replaces a page while the user types into it, with one that takes the keyboard and tells what it gets."""
    win = proof.window
    form = proof.create("html", (0, 350, 460, 200), title="Form", html=FORM)
    proof.home()
    shows(proof, form, STATUS, RED, "the form's still")
    proof.click_tile(form, header=True)
    proof.quiet()
    click_in(proof, form, GO)
    shows(proof, form, STATUS, GOLD, "the page's own button works")
    before = proof.objects()
    click_in(proof, form, SITE)
    beside, = m14.new_objects(proof, before, 1)
    require((beside["type"], beside["props"]["url"]) == ("browser", "https://release.example/notes"), f"opened {beside}")
    proof.quiet()
    proof.call("object.delete", id=beside["id"])
    proof.home()
    require(not opened.exists(), "a click opened another browser")
    win.xdo("mousemove", "--window", win.id, *page_point(proof, form, SITE), "keydown", "alt", "click", 1, "keyup", "alt")
    links = proof.wait("Alt opened the link in the user's own browser", lambda: need(
        opened.exists() and opened.read_text().split(), "nothing opened"))
    time.sleep(.3)
    links = opened.read_text().split()
    require(links == ["https://release.example/notes"], f"opened {links}")
    click_in(proof, form, (100, 72))
    shows(proof, form, STATUS, GREEN, "the field has the keyboard")
    before = proof.objects()
    text, replaced = "", Event()

    def type_on():
        nonlocal text
        while not replaced.is_set():
            text += "aq" * 10
            win.xdo("type", "--delay", 25, "aq" * 10)

    with ThreadPoolExecutor(1) as hands:
        typing = hands.submit(type_on)
        try:
            time.sleep(1)
            proof.call("object.update", id=form, props={"html": TRAP})
            shows(proof, form, STATUS, BLUE, "the new page is drawn")
            time.sleep(.5)
        finally:
            replaced.set()
        typing.result()
    require(win.process.poll() is None, "a key for the page quit the viewer")
    proof.shot("page-changed")
    state = state_of(proof, form)
    require(text.startswith(state.get("typed") or "-") and state["typed"] != text, f"the first page got {state}")
    require("leaked" not in state, f"the new page got the user's keys: {state}")
    require({id: row["frame"] for id, row in proof.objects().items()} == {id: row["frame"] for id, row in before.items()},
            "the keys changed the board")
    # However long the user pauses, their keys are not the board's until they click or press Esc.
    time.sleep(1.1)
    proof.press("q")
    time.sleep(.3)
    require(win.process.poll() is None, "a key after a pause quit the viewer")
    require("leaked" not in state_of(proof, form), "the new page got a key before the user clicked it")
    click_in(proof, form, (100, 72))
    win.xdo("type", "--delay", 30, "ok")
    proof.wait("the new page takes what the user types into it", lambda: need(state_of(proof, form).get("leaked"), "nothing"))
    proof.press("Escape")
    proof.quiet()
    proof.press("Delete")
    proof.wait("the board has the keyboard again", lambda: require(form not in proof.objects(), "still there"))
    return dict(opened=links, typed_before=len(state["typed"]), typed_in_all=len(text))


def prove_remote_links(proof):
    """In a page over SSH, a script opens nothing. The user's first click after a zoom opens a web page, and one on a link
    to a tile goes there."""
    for id in proof.objects():
        proof.call("object.delete", id=id)
    form = proof.create("html", (0, 0, 460, 330), title="Form", html=FORM)
    plan = proof.create("note", (480, 0, 420, 330), title="Plan", key="team/plan", markdown="Ship it")
    before = proof.objects()
    proof.home()
    shows(proof, form, STATUS, RED, "the form over SSH")
    proof.quiet()
    click_in(proof, form, GO)
    shows(proof, form, STATUS, GOLD, "the page's own button works")
    time.sleep(1)
    require(proof.objects().keys() == before.keys(), "a script opened a tile")
    win, (x, y, w, _) = proof.window, map(round, proof.rect(plan))
    edge = x + w // 4, y
    require(not near(win.capture().getpixel(edge), THEME["accent"], 40), "a script went to another tile")
    proof.press("Escape")
    win.xdo("mousemove", "--window", win.id, *page_point(proof, form, SITE), "keydown", "ctrl",
            "click", "--repeat", 3, "--delay", 60, 5, "click", "--repeat", 3, "--delay", 60, 4, "keyup", "ctrl", "click", 1)
    beside, = m14.new_objects(proof, before, 1)
    require((beside["type"], beside["props"]["url"]) == ("browser", "https://release.example/notes"), f"opened {beside}")
    proof.quiet()
    proof.shot("ssh-link-opened")
    proof.call("object.delete", id=beside["id"])
    proof.home()
    click_in(proof, form, PLAN)
    proof.wait("the link went to the note", lambda: require(
        near(win.capture().getpixel(edge), THEME["accent"], 40), "the note is not selected"))
    require(proof.objects().keys() == before.keys(), "a link to a tile opened another")
    proof.shot("ssh-link-to-a-tile")
    return dict(opened=beside["props"]["url"], went_to="team/plan")


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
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
    opened = box.scratch / "opened-links"
    (bin_dir / "xdg-open").write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" >> {shlex.quote(str(opened))}\n')
    (bin_dir / "xdg-open").chmod(0o700)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, _, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        root = box.scratch / "site"
        root.mkdir()
        make_video(box, root / "clip.mp4")
        (root / "src").mkdir()
        (root / "src/main.rs").write_text("fn main() {\n    println!(\"release\");\n}\n")
        board = rpc(endpoint, "board.open", root=str(root))["board"]
        proof = m12.Replay(box, endpoint, board, None, receipt, save)

        @contextmanager
        def launch(name, *link, env=env):
            link = link or ("--socket", endpoint)
            with box.child(name, viewer, *link, "--board", board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                proof.quiet()
                try:
                    yield proc
                except AssertionError:
                    if proc.poll() is None:
                        proof.window.capture().save(box.out / f"failed-{name}.png")
                    raise
                finally:
                    if proc.poll() is None:
                        box.stop(proc)
                    gone_within(box, 6)

        def quit_with(command):
            command()
            require(proof.window.process.wait(timeout=8) == 0, "the viewer did not quit cleanly")
            nothing_left(box)

        with launch("live-web-empty"):
            time.sleep(1)
            require(not browsers(box), "a browser runs for a board without pages")
            quit_with(lambda: proof.window.xdo("key", "ctrl+q"))
        video = proof.create("video", (480, 0, 420, 330), title="Demo", path="clip.mp4")
        page = proof.create("html", (0, 0, 460, 330), title="Release check", html=PAGE.replace("VIDEO", video))

        with launch("live-web"):
            proof.home()
            require(proof.camera[0] == 1, f"the tiles must paint at 100%, not {proof.camera}")
            shows(proof, page, STATUS, RED, "the page's still")
            shows(proof, video, (209, 60), RED, "the video's still")
            proof.quiet()
            proof.shot("stills")
            require(len(profiles(box)) == 1, f"one browser, not {profiles(box)}")
            # The page starts by itself meanwhile, once.
            receipt["cases"]["idle_stills"] = proof.wait("the board rests", lambda: idle(proof))
            proof.evidence("page", **prove_page(proof, page))
            proof.evidence("scroll", **prove_scroll(proof, page, video))
            proof.press("Escape")
            proof.quiet()
            proof.home()
            shows(proof, page, STATUS, GREEN, "the page rests as it was left")
            shows(proof, page, TYPED, GOLD, "the page rests as it was left")
            receipt["cases"]["idle_after_leaving"] = idle(proof)
            proof.evidence("links", **prove_links(proof, page, video))
            proof.evidence("first_click", **prove_first_click(proof, page))
            evidence, receipt["cases"]["latency_while_playing"] = prove_video(proof, video)
            proof.evidence("video", **evidence)
            proof.press("Escape")
            proof.evidence("new_tile", **prove_new_tile(proof))
            proof.evidence("replaced", **prove_replaced(proof, opened))
            # The window closes with a page in use.
            proof.home()
            proof.click_tile(page, header=True)
            proof.press("Return")
            proof.window.xdo("sleep", .5)
            quit_with(lambda: close_window(proof.window))

        with launch("live-web-killed") as proc:
            proof.home()
            shows(proof, page, STATUS, RED, "a new viewer draws the page again")
            running = browsers(box)
            require(running, "no browser runs")
            os.kill(proc.pid, signal.SIGKILL)
            proc.wait(timeout=4)
            took = gone_within(box, 6)
            nothing_left(box)
            proof.evidence("killed", browser_processes=len(running), gone_after_ms=took)

        slow_browser = box.scratch / "slow-browser"
        slow_browser.write_text('#!/bin/sh\nsleep 4\nexec google-chrome "$@"\n')
        slow_browser.chmod(0o700)
        slow = dict(env, EASL_BROWSER=str(slow_browser))

        def starting():
            require(browsers(box) and "chrome" not in " ".join(browsers(box).values()), f"not starting: {browsers(box)}")

        with launch("live-web-starting", env=slow) as proc:
            proof.home()
            proof.click_tile(page, header=True)
            proof.press("Return", "Escape")
            until("the browser starts", proc, starting)
            quit_with(lambda: close_window(proof.window))
        with launch("live-web-starting-killed", env=slow) as proc:
            proof.home()
            until("the browser starts", proc, starting)
            os.kill(proc.pid, signal.SIGKILL)
            proc.wait(timeout=4)
            took = gone_within(box, 6)
            nothing_left(box)
            proof.evidence("killed_while_starting", gone_after_ms=took)

        with launch("live-web-no-browser", env=dict(env, EASL_BROWSER=str(box.scratch / "none"))):
            proof.home()
            proof.shot("needs-chrome", notice(proof, page, "Needs Chrome"))
            quit_with(lambda: proof.window.xdo("key", "ctrl+q"))

        remote, calls, ssh_bin = (box.scratch / name for name in ("remote", "ssh-calls", "ssh-bin"))
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        with launch("live-web-ssh", "--ssh", TARGET, env=dict(env, PATH=f"{ssh_bin}{os.pathsep}{env['PATH']}")):
            proof.home()
            shows(proof, page, STATUS, RED, "a page over SSH")
            shows(proof, video, (209, 60), RED, "a video over SSH")
            proof.click_tile(video, header=True)
            proof.press("Return", "space")
            shows(proof, video, (209, 60), BLUE, "a video plays over SSH")
            proof.shot("ssh-video-playing")
            proof.press("Escape")
            proof.evidence("answer", **prove_answer(proof))
            proof.evidence("remote_links", **prove_remote_links(proof))
            quit_with(lambda: close_window(proof.window))
        latency = receipt["cases"]["latency_while_playing"]
        require(latency["main_thread_ran_max_ms"] < STALL_MS, f"the main thread was busy for {STALL_MS} ms or more: {latency}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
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
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "live HTML and video tiles on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
