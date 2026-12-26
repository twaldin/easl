#!/usr/bin/env python3
"""Prove a terminal tile's keys, styles, cursor and selections against private X11, easld and zmx. Requires xclip."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import subprocess
import sys

sys.dont_write_bytecode = True

from prove_m12_x11 import Replay
from prove_x11 import (config_dir, TERMINAL_PROMPT, Window, interrupts, isolate, match, owned_terminal_board, record,
                       require, rpc, software_display, terminal_glyphs, until)

PLAIN, DIM = (200, 120, 40), (110, 70, 30)
# Prints what it is sent, and does what some of the keys say.
PROGRAM = r'''
import base64, os, select, signal, sys, termios, tty
kept = termios.tcgetattr(0)

def sized():
    size = os.get_terminal_size()
    with open("size.new", "w") as out:
        out.write(f"{size.columns} {size.lines}")
    os.replace("size.new", "size")

sized()
# The signal is something to read, as Python does nothing about one that comes just before it waits for a key.
resized, wake = os.pipe()
os.set_blocking(wake, False)
signal.set_wakeup_fd(wake)
signal.signal(signal.SIGWINCH, lambda *_: None)
does = {
    b"b": "\x1b[6 q", b"u": "\x1b[4 q", b"o": "\x1b[0 q",
    b"k": "\x1b[>1u", b"p": "\x1b[<u", b"w": "\x1b[?2004h",
    b"c": "\x1b]52;c;" + base64.b64encode(b"from the program").decode() + "\x07",
    b"n": "\x07",
}
blocks = "\u2588" * 6
page = (
    "\x1b[?25h\x1b[H\x1b[2J"
    f"\x1b[38;2;200;120;40m{blocks}\x1b[2m{blocks}\x1b[0m\r\n"
    f"\x1b[7;38;2;200;120;40m      \x1b[0;8;38;2;200;120;40m{blocks}\x1b[0m\r\n"
    "\r\nselected-word\r\n\r\n"
)
try:
    tty.setraw(0)
    os.write(1, page.encode())
    with open("keys", "ab", 0) as log:
        while True:
            ready, _, _ = select.select([0, resized], [], [])
            if resized in ready:
                os.read(resized, 64)
                sized()
            if 0 not in ready:
                continue
            got = os.read(0, 4096)
            log.write(got.hex().encode() + b"\n")
            if got == b"q":
                break
            if got in does:
                # The mark shows once the terminal has read what is before it.
                mark = f"\x1b7\x1b[8;1H\x1b[48;2;{got[0]};40;200m \x1b[0m\x1b8"
                os.write(1, (does[got] + mark).encode())
finally:
    termios.tcsetattr(0, termios.TCSADRAIN, kept)
'''

# Another viewer: it runs a command in a terminal of the size given first, and types a key.
OTHER = r'''
import fcntl, os, pty, struct, sys, termios
pid, terminal = pty.fork()
if not pid:
    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("4H", int(sys.argv[1]), int(sys.argv[2]), 0, 0))
    os.execv(sys.argv[3], sys.argv[3:])
os.read(terminal, 65536)
os.write(terminal, b"x")
while os.read(terminal, 65536):
    pass
'''


def journey(box, viewer, easld, receipt, save, *, zmx):
    for key in ("PATH", "LD_LIBRARY_PATH", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, bindir = box.home / "desktop-config", box.home / ".local/bin"
    config_dir(config)
    bindir.mkdir(parents=True)
    # Slow once there is a file `slow`, as zmx is on a busy machine.
    slow = box.home / "slow"
    (bindir / "zmx").write_text(f'#!/bin/sh\n[ ! -e "{slow}" ] || sleep 2\nexec "{zmx}" "$@"\n')
    (bindir / "zmx").chmod(0o700)
    (box.cwd / "probe.py").write_text(PROGRAM)
    ghostty = Path(box.env["XDG_CONFIG_HOME"]) / "ghostty"
    ghostty.mkdir(parents=True)
    (ghostty / "config").write_text("keybind = shift+f9=text:bound\\n\n")
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bindir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Replay(box, endpoint, board, None, receipt, save)
        term = proof.create("terminal", (0, 0, 480, 260), title="Keys")
        proof.create("note", (560, 15, 110, 78), title="Beside", markdown="Beside")
        with box.child("terminal", viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env) as (proc, proof.log):
            proof.window = win = Window(box, display, proc)
            until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            proof.home()
            x, y, w, h = proof.rect(term)
            body = (x + 2, y + 26, x + w - 2, y + h - 2)
            proof.wait("the terminal is attached", lambda: terminal_glyphs(win.capture(), body, TERMINAL_PROMPT))
            keys, seen, heard = box.cwd / "keys", 0, {}

            def hears(label, expected):
                """What the program has been sent since the last call is `expected`."""
                nonlocal seen

                def check():
                    lines = keys.read_text().split() if keys.exists() else []
                    got = b"".join(map(bytes.fromhex, lines[seen:]))
                    require(got == expected, f"{label}: the program got {got!r}, not {expected!r}")
                    return len(lines)

                seen = proof.wait(label, check)
                heard[label] = repr(expected)[2:-1]
                proof.evidence("keys", **heard)

            def press(label, chord, expected):
                win.xdo("key", "--window", win.id, chord)
                hears(label, expected)

            def tell(key):
                press(f"told {key}", key, key.encode())
                proof.wait(f"the terminal has taken {key}", lambda: require(
                    win.capture().getpixel(cell(7, 0)) == (ord(key), 40, 200), f"no mark after {key}"))

            def selection(name, expected):
                def check():
                    result = box.run("xclip", "-selection", name, "-target", "UTF8_STRING", "-out", env=win.env)
                    require(result.returncode == 0 and result.stdout == expected, f"{name}: {result.stdout!r}")
                proof.wait(f"{name} holds {expected!r}", check)

            proof.click(x + w // 2, y + h - 40)
            proof.type("python3 probe.py")
            proof.press("Return")

            # The cells, measured from the blocks that the program draws.
            def cells():
                image = win.capture()
                row = next((row for row in range(y + 27, y + 60) if image.getpixel((x + 12, row)) == PLAIN), None)
                require(row is not None, "the program's blocks do not show")
                run = [col for col in range(x + 2, x + 200) if image.getpixel((col, row)) == PLAIN]
                down = [r for r in range(row, row + 60) if image.getpixel((x + 12, r)) == PLAIN]
                require(run[-1] - run[0] == len(run) - 1, f"gaps between blocks: {run}")
                require(down[-1] - down[0] == len(down) - 1, f"gaps between rows: {down}")
                # A cell can have half a pixel.
                return run[0], row, len(run) / 6, len(down) / 2

            left, top, cw, ch = proof.wait("blocks meet on whole pixels", cells)

            def cell(row, col, dx=.5, dy=.5):
                return round(left + (col + dx) * cw), round(top + (row + dy) * ch)

            def styles(image):
                pixels = [image.getpixel(cell(*at)) for at in ((0, 2), (0, 8), (1, 2), (1, 8))]
                paper = image.getpixel(cell(2, 2))
                half = tuple((a + b) / 2 for a, b in zip(PLAIN, paper))
                require(pixels[0] == PLAIN and pixels[2] == PLAIN, f"plain and reverse video: {pixels}")
                require(all(abs(a - b) <= 2 for a, b in zip(pixels[1], half)), f"dim is {pixels[1]}, not {half}")
                require(pixels[3] == paper, f"hidden text shows: {pixels[3]}")
                return dict(cell=(cw, ch), plain=pixels[0], dim=pixels[1])

            proof.shot("01-styles", styles)

            def cursor(shape):
                spots = dict(left=(.02, .5), middle=(.5, .5), bottom=(.5, .97))
                lit = dict(block={"left", "middle", "bottom"}, bar={"left"}, underline={"bottom"}, hollow={"left", "bottom"})

                def check(image):
                    paper = image.getpixel(cell(2, 2))
                    seen = {name for name, (dx, dy) in spots.items() if image.getpixel(cell(5, 0, dx, dy)) != paper}
                    require(seen == lit[shape], f"the cursor is lit at {sorted(seen)}, not as a {shape}")
                    return dict(cursor=shape)
                return check

            proof.shot("02-cursor-block", cursor("block"))
            tell("b")
            proof.shot("03-cursor-bar", cursor("bar"))
            tell("u")
            proof.shot("04-cursor-underline", cursor("underline"))
            tell("o")

            press("Enter", "Return", b"\r")
            press("Shift+Enter", "shift+Return", b"\x1b[27;2;13~")
            press("Ctrl+Enter", "ctrl+Return", b"\x1b[27;5;13~")
            press("Alt+Enter", "alt+Return", b"\x1b\r")
            press("Shift+Tab", "shift+Tab", b"\x1b[Z")
            press("Alt+B", "alt+b", b"\x1bb")
            press("Ctrl+Left", "ctrl+Left", b"\x1b[1;5D")
            press("Shift+2", "at", b"@")
            press("Shift+F9, bound in Ghostty", "shift+F9", b"bound\n")
            # Every one is the program's, also those that are the board's shortcuts elsewhere.
            chords = {f"ctrl+{key}": bytes((ord(key) & 31,)) for key in "abcdefghijklmnopqrstuvwxyz"} | {
                "ctrl+space": b"\0", "ctrl+bracketleft": b"\x1b", "ctrl+backslash": b"\x1c", "ctrl+bracketright": b"\x1d",
                "ctrl+shift+6": b"\x1e", "ctrl+shift+minus": b"\x1f", "ctrl+slash": b"\x1f"}
            win.xdo("key", "--window", win.id, "--delay", 40, *chords)
            hears("Ctrl with each letter and symbol", b"".join(chords.values()))
            # With Shift the board's shortcuts open, and what is typed there does not reach the program.
            for name, chord in (("Go to", "ctrl+shift+p"), ("Write Prompt", "ctrl+shift+i")):
                proof.press(chord)
                proof.type("beside")
                proof.press("Escape")
                press(f"after {name}", "x", b"x")
            tell("k")
            press("Shift+Enter (kitty)", "shift+Return", b"\x1b[13;2u")
            press("Escape (kitty)", "Escape", b"\x1b[27u")
            tell("p")
            press("Escape", "Escape", b"\x1b")

            # A dead key and the letter after it. The layout has it, as a key that xdotool maps for a moment ends it.
            layout = box.run("setxkbmap", "-layout", "us", "-variant", "intl", env=win.env)
            require(layout.returncode == 0, f"setxkbmap failed: {layout.stderr!r}")
            win.xdo("key", "--window", win.id, "--delay", 60, "dead_acute", "e")
            hears("dead acute, e", "é".encode())

            tell("w")
            word = cell(3, 3)
            win.xdo("mousemove", "--window", win.id, *word, "click", "--repeat", 2, "--delay", 60, 1)
            selection("primary", b"selected")
            win.xdo("click", 2)
            hears("middle click", b"\x1b[200~selected\x1b[201~")
            subprocess.run(("xclip", "-selection", "primary", "-in"), input=b"two\nlines", env=win.env, check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
            win.xdo("click", 2)
            hears("middle click pastes another program's selection", b"\x1b[200~two\rlines\x1b[201~")

            # A setting takes hold while the program runs, and it hears of its new size.
            def grid():
                return tuple(map(int, (box.cwd / "size").read_text().split()))

            before = grid()
            settings = json.loads((config / "settings.json").read_text())
            settings["terminal"] = dict(copyOnSelect=True, fontSize=20)
            (config / "settings.new").write_text(json.dumps(settings))
            (config / "settings.new").replace(config / "settings.json")

            def larger():
                now = grid()
                require(now[0] < before[0] * .75 and now[1] < before[1] * .75, f"the grid is {now}, and was {before}")
                return dict(before=before, after=now)

            proof.evidence("font size", **proof.wait("the program has a smaller grid", larger))
            left, top, cw, ch = proof.wait("larger blocks meet on whole pixels", cells)
            win.xdo("mousemove", "--window", win.id, *cell(3, 3), "click", "--repeat", 2, "--delay", 60, 1)
            selection("clipboard", b"selected")

            tell("c")
            selection("clipboard", b"from the program")
            tell("n")
            title = (x + w - 200, y + 3, x + w - 5, y + 24)

            def bell(image):
                lit = sum(min(rgb) > 200 for rgb in image.crop(title).getdata())
                require(lit >= 12, f"the title shows no bell: {lit} bright pixels")
                return dict(bright=lit)

            proof.shot("05-bell", bell)

            # Without the keys the cursor is hollow, and the program's own shape is as it was.
            tell("b")
            proof.click(x + w + 20, y + h + 60)
            proof.shot("06-cursor-hollow", cursor("hollow"))

            # Another viewer types in a terminal of twice the rows and columns, and the tile shows all of it.
            own = grid()
            other = (sys.executable, "-c", OTHER, 2 * own[1], 2 * own[0], zmx, "attach", f"canvas-{term}")
            with box.child("other-viewer", *map(str, other), env=env):
                hears("the other viewer's key", b"x")

                def drawn(image, scale):
                    row = [[image.getpixel((col, line)) for col in range(x + 2, x + w - 2)].count(PLAIN)
                           for line in range(y + 27, y + 60)]
                    share = max(row) / (6 * cw)
                    require(abs(share - scale) < .07, f"cells are {share:.2f} of their size, not {scale}")
                    return dict(share=round(share, 2), grid=grid())

                proof.shot("07-another-viewers-size", lambda image: drawn(image, .53))
                require(grid() == (2 * own[0], 2 * own[1]), f"the grid is {grid()}, though nobody typed here")
                proof.click(x + w // 2, y + h - 40)
                press("a key here", "x", b"x")
                proof.wait("the program has the tile's grid", lambda: require(grid() == own, f"the grid is {grid()}"))
                proof.shot("08-own-size", lambda image: drawn(image, 1))

            # A click on a terminal that attaches again, as after a change of boards, and what is typed right after it.
            def switch(name, shows):
                proof.press("b")
                proof.type(name)
                proof.press("Return")
                proof.wait(f"board {name}", lambda: require(
                    match(win.capture().getpixel((x + w // 2, y + 13)), "header") == shows, f"{name} does not show"))

            proof.click(x + w + 20, y + h + 60)
            other_root = box.home / "second"
            other_root.mkdir()
            rpc(endpoint, "board.open", root=str(other_root))
            switch("second", False)
            slow.touch()
            switch(box.cwd.name, True)
            win.xdo("mousemove", "--window", win.id, x + w // 2, y + h - 40, "click", 1, "type", "my text")
            hears("typed after the click on a terminal that attaches", b"my text")
            slow.unlink()
            proof.click(x + w + 20, y + h + 60)
            proof.window.quit()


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
    for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "A terminal's keys, styles and selections on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
