#!/usr/bin/env python3
"""Prove on private X11 and easld that the first turn of the wheel over a tile that was never clicked scrolls what is in
it, that a turn which began there stays there and the next one at the end moves the board, that a scroll bar and the text
of a note take a drag there, that a page scrolls right after a zoom to it, and that few of a board's pages run."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

sys.dont_write_bytecode = True

import prove_m12_x11 as m12
from prove_live_web_x11 import browsers, gone_within, nothing_left, page_point, pixel, shows
from prove_m14_x11 import BLUE, GOLD, GREEN, RED, near, tile_body
from prove_x11 import (config_dir,
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, rpc, sha256,
    software_display, until,
)

SIZE, STEP = 300, 320
# One notch takes a page from red to gold, and many to green.
BANDS = "".join(f'<div style="height: {high}px; background: rgb{color}"></div>'
                for high, color in ((100, RED), (100, GOLD), (600, BLUE), (500, GREEN)))
PAGE = f'<style>body {{ margin: 0; padding: 0 }}</style>{BANDS}'
PAGES = dict(
    page=PAGE,
    box=f'<style>body {{ margin: 0; padding: 0; overflow: hidden }}</style><div style="height: 260px; overflow: auto">{BANDS}</div>',
    clock=PAGE + """<div id="clock" style="position: fixed; right: 20px; top: 20px; width: 60px; height: 20px"></div>
<script>let n = 0; setInterval(() => { document.getElementById('clock').style.background = n++ % 2 ? '#246' : '#642'; }, 1000);</script>""",
)
# Where a page shows which of its bands is there.
SPOT = (60, 50)
# Of these the board has more than may run at once.
MANY, RUNNING = 16, 11


def view(proof):
    return proof.call("view.get")["viewport"]


def wheel(proof, button, times=1):
    proof.window.xdo("click", "--repeat", times, "--delay", 12, button)


def body(proof, tile):
    x, y, w, h = tile_body(proof.rect(tile))
    return tuple(map(round, (x + 6, y + 6, x + w - 6, y + h - 6)))


def look(proof, tile):
    return proof.window.capture().crop(body(proof, tile)).tobytes()


def drag(proof, start, end):
    move = ("mousemove", "--window", proof.window.id)
    middle = [(a + b) / 2 for a, b in zip(start, end)]
    steps = [arg for point in (start, middle, end) for arg in (*move, *map(round, point), "sleep", ".08")]
    proof.window.xdo(*steps[:7], "mousedown", 1, "sleep", ".08", *steps[7:], "mouseup", 1)


def prove_turns(proof, name, tile):
    """One notch scrolls, many more leave the board alone, and one more after a pause moves it."""
    is_page = name in PAGES
    proof.home()
    left, top, right, bottom = body(proof, tile)
    middle = (left + right) // 2, (top + bottom) // 2
    if is_page:
        shows(proof, tile, SPOT, RED, f"the {name} as it opens")
    else:
        # What the pointer lights up is no scrolling.
        proof.move(middle)
        proof.quiet()
    before, rests = look(proof, tile), view(proof)
    began = time.monotonic()
    proof.window.xdo("mousemove", "--window", proof.window.id, *middle, "click", 5)
    if is_page:
        shows(proof, tile, SPOT, GOLD, f"the first notch over the {name}")
    else:
        proof.wait(f"the first notch over the {name}", lambda: require(look(proof, tile) != before, "nothing moved"))
    first = round((time.monotonic() - began) * 1000)
    wheel(proof, 5, 90)
    if is_page:
        shows(proof, tile, SPOT, GREEN, f"the end of the {name}")
    time.sleep(.8)
    proof.quiet()
    require(view(proof) == rests, f"a turn in the {name} moved the board")
    proof.shot(f"{name}-at-its-end")
    wheel(proof, 5)
    proof.wait(f"at the end of the {name} the wheel is the board's", lambda: require(view(proof) != rests, "it rests"))
    return first


def prove_bar(proof, name, tile, head):
    proof.home()
    frames = {id: o["frame"] for id, o in proof.objects().items()}
    zoom, (x, y, w, _) = proof.camera[0], proof.rect(tile)
    proof.move((480, 4))
    if name in PAGES:
        # Its picture of the last time shows it at its end, and a press on what is not there any more does nothing.
        shows(proof, tile, SPOT, RED, f"the {name} as it opens")
    proof.quiet()
    before = look(proof, tile)
    at = x + w - 6 * zoom
    drag(proof, (at, y + (head + 14) * zoom), (at, y + (head + 110) * zoom))
    proof.wait(f"the bar of the {name} scrolls it", lambda: require(look(proof, tile) != before, "nothing moved"))
    if name in PAGES:
        proof.wait(f"the bar of the {name} scrolls it", lambda: require(
            not near(pixel(proof, tile, SPOT), RED, 18), "it shows its top"))
    proof.quiet()
    proof.shot(f"{name}-by-its-bar")
    require({id: o["frame"] for id, o in proof.objects().items()} == frames, f"the bar of the {name} moved a tile")
    proof.press("Escape")


def prove_note_text(proof, note):
    proof.home()
    proof.press("Escape")
    frames = {id: o["frame"] for id, o in proof.objects().items()}
    proof.set_clip("nothing was copied")
    drag(proof, page_point(proof, note, (24, 100)), page_point(proof, note, (200, 160)))
    proof.quiet()
    proof.shot("note-text-selected")
    proof.press("ctrl+c")
    copied = proof.wait("the text that was dragged over is copied", lambda: said(proof.clip()))
    require({id: o["frame"] for id, o in proof.objects().items()} == frames, "a drag in the text of a note moved a tile")
    proof.press("ctrl+Escape", "Escape")
    return copied


def said(text):
    require("Paragraph" in text, f"the clipboard has {text!r}")
    return text


def prove_after_zoom(proof, page):
    """A double-click on its title takes the view to the page, and the wheel scrolls it there at once."""
    proof.home()
    rests = view(proof)
    x, y, w, _ = proof.rect(page)
    proof.window.xdo("mousemove", "--window", proof.window.id, round(x + w / 3), round(y + TILE_HEADER * proof.camera[0] / 2),
                     "click", "--repeat", 2, "--delay", 60, 1)

    def zoomed():
        now = view(proof)
        require(now["zoom"] > rests["zoom"], "not zoomed")
        return now
    now = proof.wait("the view goes to the page", zoomed)
    proof.camera = now["zoom"], -now["rect"]["x"] * now["zoom"], -now["rect"]["y"] * now["zoom"]
    left, top, right, bottom = body(proof, page)
    began = time.monotonic()
    proof.window.xdo("mousemove", "--window", proof.window.id, (left + right) // 2, (top + bottom) // 2, "click", 5)
    shows(proof, page, SPOT, GOLD, "the first notch after a zoom")
    return round((time.monotonic() - began) * 1000)


def renderers(box):
    count = 0
    for pid in browsers(box):
        try:
            count += b"--type=renderer" in Path(f"/proc/{pid}/cmdline").read_bytes()
        except OSError:
            pass
    return count


def site(box):
    root = box.scratch / "site"
    root.mkdir()
    (root / "long.rs").write_text("".join(f"let line_{n} = {'1' * (n * n * 31 % 23 + 1)};\n" for n in range(60)))

    def git(*args):
        subprocess.run(("git", "-c", "user.name=Proof", "-c", "user.email=proof@example.com", *args), cwd=root, env=box.env,
                       stdout=subprocess.DEVNULL, check=True, timeout=10)
    git("init", "-q")
    git("add", ".")
    git("commit", "-qm", "one")
    (root / "long.rs").write_text("".join(f"let row_{n} = {'2' * (n * n * 13 % 19 + 1)};\n" for n in range(60)))
    return root


def tiles(proof):
    frames = ((n % 4 * STEP, n // 4 * STEP, SIZE, SIZE) for n in range(7))
    made = {name: proof.create("html", next(frames), title=name, html=html) for name, html in PAGES.items()}
    made["note"] = proof.create("note", next(frames), title="Notes",
                                markdown="# Notes\n\n" + "\n\n".join(f"Paragraph {n} of these notes" for n in range(40)))
    made["code"] = proof.create("code", next(frames), path="long.rs")
    made["changes"] = proof.create("changes", next(frames), title="Changes")
    made["question"] = proof.create("question", next(frames), question="Which one?", status="open", asker=dict(name="Reviewer"),
                                    options=[dict(id=f"o{n}", label=f"Option {n}", why=f"Reason {n}") for n in range(14)])
    return made


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config = box.home / "desktop-config"
    config_dir(config)
    # `view.get` says where the board is.
    settings = config / "settings.json"
    settings.write_text(json.dumps(json.loads(settings.read_text()) | dict(serveAgents=True)))
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, _, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        board = rpc(endpoint, "board.open", root=str(site(box)))["board"]
        proof = m12.Replay(box, endpoint, board, None, receipt, save)

        @contextmanager
        def launch(name):
            with box.child(name, viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                proof.wait("the viewer answers for its view", lambda: view(proof))
                proof.quiet()
                try:
                    yield
                    proof.window.xdo("key", "ctrl+q")
                    require(proc.wait(timeout=8) == 0, "the viewer did not quit cleanly")
                    nothing_left(box)
                except AssertionError:
                    if proc.poll() is None:
                        proof.window.capture().save(box.out / f"failed-{name}.png")
                    raise
                finally:
                    if proc.poll() is None:
                        box.stop(proc)
                    gone_within(box, 6)

        made = tiles(proof)
        with launch("scroll-tiles"):
            for name, tile in made.items():
                proof.evidence(f"turn-{name}", first_notch_ms=prove_turns(proof, name, tile))
        # Each as it opens, at its top.
        with launch("scroll-bars"):
            for name, head in (("page", TILE_HEADER), ("note", TILE_HEADER), ("question", TILE_HEADER), ("changes", 90)):
                prove_bar(proof, name, made[name], head)
            proof.evidence("bars", dragged=True)
        with launch("scroll-note-text"):
            proof.evidence("note-text", copied=prove_note_text(proof, made["note"]))
        for tile in made.values():
            proof.call("object.delete", id=tile)

        pages = [proof.create("html", (n % 4 * STEP, n // 4 * STEP, SIZE, SIZE), title=f"Page {n}", html=PAGE) for n in range(MANY)]
        with launch("scroll-many"):
            proof.home()
            for n in (0, 6, MANY - 1):
                shows(proof, pages[n], SPOT, RED, "a page's still")
            proof.evidence("after-zoom", first_notch_ms=[prove_after_zoom(proof, pages[n]) for n in (0, 6, MANY - 1)])
            proof.home()
            proof.move((480, 4))
            time.sleep(5)
            running = renderers(box)
            proof.evidence("many", pages=MANY, renderers=running, processes=len(browsers(box)))
            require(4 <= running <= RUNNING, f"{running} pages run of {MANY}")
            proof.shot("many")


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
               "scrolling on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
