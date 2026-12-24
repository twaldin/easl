#!/usr/bin/env python3
"""Prove live HTML and video tiles on private X11 and easld, without a Mac app: stills, clicks, typing, page messages,
scrolling and its handover, playing, pausing and seeking, a new HTML tile, SSH, and that no browser or file of it is left."""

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

import prove_m11_x11 as m11
import prove_m12_x11 as m12
import prove_m14_x11 as m14
from prove_m14_x11 import BLUE, FAKE_SSH, GOLD, GREEN, RED, STALL_MS, TARGET, idle, near, tile_body
from prove_x11 import (
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, rpc, sha256,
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
  at('run').onclick = () => { at('status').style.background = 'rgb(40,180,90)'; };
  at('name').oninput = (e) => {
    if (e.target.value === 'easl 15') { at('typed').style.background = 'rgb(230,170,40)'; say(canvasKit.setState('name', e.target.value)); }
  };
  at('submit').onclick = () => say(canvasKit.submit(['name']));
  at('code').onclick = () => say(canvasKit.openCode('src/main.rs', { line: 2 }));
  at('demo').onclick = () => say(canvasKit.goTo({ id: 'VIDEO' }));
  at('send').onclick = () => say(canvasKit.send({ text: 'Ship it' }));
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
    for name in (".config/google-chrome", ".cache/google-chrome", ".pki"):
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


def pixel(proof, tile, point):
    x, y, _, _ = tile_body(proof.rect(tile))
    return proof.window.capture().getpixel((round(x + point[0]), round(y + point[1])))


def state_of(proof, page):
    return proof.call("object.get", id=page)["object"]["props"].get("state", {})


def shows(proof, tile, point, color, label):
    def check():
        found = pixel(proof, tile, point)
        require(near(found, color, 18), f"{label}: {found}, not {color}")
        return found
    return proof.wait(label, check)


def click_in(proof, tile, point):
    x, y, _, _ = tile_body(proof.rect(tile))
    proof.click(x + point[0], y + point[1])


def header(proof, tile, text):
    x, y, w, _ = proof.rect(tile)
    return lambda im: m11.reading(im, (round(x + w / 2), round(y + 2), round(x + w - 4), round(y + TILE_HEADER)), text)


def says(proof, page, text):
    x, y, _, _ = tile_body(proof.rect(page))
    crop = tuple(round(a + b) for a, b in zip(SAID, (x, y, x, y)))
    return lambda im: m11.reading(im, crop, text)


def prove_page(proof, page):
    click_in(proof, page, STATUS)
    proof.quiet()
    require(near(pixel(proof, page, STATUS), RED), "selecting the tile ran its page")
    began = time.monotonic()
    click_in(proof, page, RUN)
    shows(proof, page, STATUS, GREEN, "the click that opened the page pressed its button")
    opened_ms = round((time.monotonic() - began) * 1000)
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
    proof.shot("html-send-refused", says(proof, page, "canvasKit.send is unsupported"))
    return dict(opened_ms=opened_ms, state=state, submitted=submitted)


def prove_links(proof, page, video):
    before = proof.objects()
    click_in(proof, page, CODE)
    code, = m14.new_objects(proof, before, 1)
    require(code["type"] == "code" and code["props"]["path"].endswith("/src/main.rs") and code["props"]["range"]["start"] == 2,
            f"opened {code}")
    proof.quiet()
    proof.call("object.delete", id=code["id"])
    proof.home()
    proof.click_tile(page, header=True)
    proof.quiet()
    click_in(proof, page, DEMO)
    x, y, w, _ = map(round, proof.rect(video))
    proof.wait("the page went to the video", lambda: require(
        near(proof.window.capture().getpixel((x + w // 4, y)), (0x9e, 0xc5, 0xff), 40), "the video is not selected"))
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
    until("the moving part plays", proof.window.process, lambda: require(frames_differ(proof, video, .2), "still"))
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
    proof.shot("new-html-tile", lambda im: m11.reading(im, tuple(map(round, (x + 4, y + TILE_HEADER, x + w - 4, y + h - 4))), "Untitled"))
    proof.press("Delete")
    proof.wait("the new tile was the one selected", lambda: require(proof.objects().keys() == before.keys(), "still there"))
    return dict(frame=added["frame"])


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
    config.mkdir()
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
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
            quit_with(lambda: proof.window.xdo("key", "q"))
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
            receipt["cases"]["idle_stills"] = idle(proof)
            proof.evidence("page", **prove_page(proof, page))
            proof.evidence("scroll", **prove_scroll(proof, page, video))
            proof.press("Escape")
            proof.quiet()
            proof.home()
            shows(proof, page, STATUS, GREEN, "the page rests as it was left")
            shows(proof, page, TYPED, GOLD, "the page rests as it was left")
            receipt["cases"]["idle_after_leaving"] = idle(proof)
            click_in(proof, page, SAID)
            proof.evidence("links", **prove_links(proof, page, video))
            evidence, receipt["cases"]["latency_while_playing"] = prove_video(proof, video)
            proof.evidence("video", **evidence)
            proof.press("Escape")
            proof.evidence("new_tile", **prove_new_tile(proof))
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

        with launch("live-web-no-browser", env=dict(env, EASL_BROWSER=str(box.scratch / "none"))):
            proof.home()
            proof.shot("needs-chrome", header(proof, page, "Needs Chrome"))
            quit_with(lambda: proof.window.xdo("key", "q"))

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
            quit_with(lambda: close_window(proof.window))
        slow = receipt["cases"]["latency_while_playing"]
        require(not slow["stalls"], f"inputs took {STALL_MS} ms or more: {slow}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False, html_video=False)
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
