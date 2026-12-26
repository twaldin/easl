#!/usr/bin/env python3
"""Prove that agents see a board without the Mac app: `easl render` of each kind of tile, of several, of an area, of
all that a tile holds and of a board on a background tab, and `easl view.snapshot`, while the user's window keeps every
pixel. Each picture is compared with the tile in the window. A note that quotes a file follows it in both, and a click
opens the code. On private X11, easld and zmx; requires bun, git, Tesseract and Chrome. Record PNGs, a sheet of pairs
and receipt.json."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import signal
import statistics
import subprocess
import sys
import time

sys.dont_write_bytecode = True

from PIL import Image, ImageChops, ImageDraw, ImageStat

from prove_client_link_x11 import Proof, no_browsers
from prove_m10_x11 import text_lines
from prove_m11_x11 import words
from prove_x11 import (
    SIGNALS, Window, interrupts, isolate, owned_terminal_board, quiet, record, require, rpc, sha256, software_display,
    until,
)

SCREEN = (1760, 1240)
# On the board, and in the window once that shows all of it at 100%.
W, H, GAP = 400, 260, 20
CODE = """use crate::money::Money;

pub struct Cart {
    lines: Vec<Line>,
    discount: Option<Discount>,
}

impl Cart {
    /// What the buyer pays, after the discount.
    pub fn total(&self) -> Money {
        let sum: Money = self.lines.iter().map(Line::price).sum();
        match &self.discount {
            Some(discount) => discount.apply(sum),
            None => sum,
        }
    }
}
"""
NOTE = """# Release

- [x] Browser tiles
- [ ] Notes for the release

| Check | State |
|---|---|
| Linux | passed |

The panel lists **what waits**.
"""
FLOW = "# Flow\n\n```mermaid\ngraph LR\n  A[Cart] --> B[Pay]\n  B --> C[Ship]\n```\n"
BANDS = ("<style>body{padding:0}div{height:200px}</style><div style='background:#f00'></div>"
         "<div style='background:#00f'></div><div style='background:#0f0'></div>")
SHELL = "printf '\\033[1mcart\\033[0m \\033[32mmain\\033[0m\\n\\n'; for n in 1 2 3; do echo \"line $n of the output\"; done; exec cat"


def files(root):
    """The files that the tiles show, in a repository with one change."""
    def git(*args):
        subprocess.run(["git", "-C", root, "-c", "user.name=Proof", "-c", "user.email=proof@example.com", *args],
                       check=True, capture_output=True)
    root.mkdir()
    (root / "cart.rs").write_text(CODE)
    (root / "long.rs").write_text("".join(f"fn line_{n}() {{ let value = {n}; }}\n" for n in range(1, 301)))
    picture = Image.new("RGB", (800, 460), "#224466")
    ImageDraw.Draw(picture).ellipse((220, 50, 580, 410), fill="#ffcc33")
    picture.save(root / "sun.png")
    git("init", "-q", "-b", "main")
    git("add", ".")
    git("commit", "-qm", "Start")
    (root / "cart.rs").write_text(CODE.replace("None => sum,", "None => sum.rounded(),"))


def cell(column, row):
    return dict(x=column * (W + GAP), y=row * (H + GAP), w=W, h=H)


class Pictures(Proof):
    def create(self, kind, frame, /, *, board=None, **props):
        return self.call("object.create", board=board or self.board, type=kind, frame=frame, overlap="allow",
                         props=props)["object"]["id"]

    def render(self, name, target, *args, board=None):
        out = self.box.out / f"{name}.png"
        reply = self.easl("render", target, "--board", board or self.board, "--out", out, "--timeoutMs", 20000, *args)
        with Image.open(out) as file:
            image = file.convert("RGB")
        require(reply["path"] == str(out) and image.size == (reply["width"], reply["height"]), f"render {name}: {reply}")
        return reply, image

    def in_window(self, frame):
        """Where the window has `frame` of the board."""
        view = self.call("view.get", board=self.board)["viewport"]
        require(view["zoom"] == 1, f"the window is not at 100%: {view}")
        x, y = round(frame["x"] - view["rect"]["x"]), round(frame["y"] - view["rect"]["y"])
        return x, y, x + round(frame["w"]), y + round(frame["h"])


def settled(proof):
    quiet(proof.window.process, still=1.5, timeout=60)
    return proof.window.capture()


def rendered(reply, ids):
    states = {drawn["id"]: (drawn["state"], drawn.get("reason")) for drawn in reply["objects"]}
    require(all(states.get(id) == ("rendered", None) for id in ids), f"not all of {ids} are drawn: {reply['objects']}")


def colors(image):
    return len(image.getcolors(1 << 20) or range(1 << 20))


def journey(box, viewer, easld, receipt, save, *, zmx, bun):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, second, repo = box.home / "desktop-config", box.scratch / "second", box.cwd / "shop"
    config.mkdir()
    second.mkdir()
    files(repo)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, _, namespace, _ = host
        display, env = software_display(box, stack, SCREEN)
        env = dict(env, PATH=f"{zmx.parent}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        (box.home / "proof-shell").write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
        board = rpc(endpoint, "board.open", root=str(repo))["board"]
        box.identities[board] = "<board>"
        proof = Pictures(box, endpoint, board, bun, receipt, save)
        shell = ["/bin/sh", "-c", SHELL]
        tiles = dict(
            terminal=proof.create("terminal", cell(0, 0), title="Shell", cwd=str(box.cwd), command=shell),
            note=proof.create("note", cell(1, 0), markdown=NOTE),
            question=proof.create("question", cell(2, 0), question="Ship it to everyone?", asker=dict(name="release"), recommended="ten", options=[
                dict(id="ten", label="10% first", why="Rolls back in a minute"), dict(id="all", label="Everyone")]),
            code=proof.create("code", cell(3, 0), path="cart.rs"),
            changes=proof.create("changes", cell(0, 1), base="HEAD", paths=["cart.rs"]),
            image=proof.create("image", cell(1, 1), path="sun.png"),
            html=proof.create("html", cell(2, 1), title="Bands", html=BANDS),
            flow=proof.create("note", cell(3, 1), markdown=FLOW),
            shape=proof.create("shape", dict(x=0, y=570, w=160, h=90), kind="rectangle", text="Shop", color="blue", fill=True),
            ink=proof.create("shape", dict(x=20, y=720, w=160, h=60), kind="ink", color="red",
                             points=[[0, 0], [40, 60], [80, 10], [120, 55], [160, 5]]),
            long=proof.create("code", cell(1, 2), path="long.rs"),
            letter=proof.create("note", cell(2, 2), markdown="# Letter\n\n" + "\n\n".join(
                f"Paragraph {n} of a long letter." for n in range(1, 81))),
        )
        bank = proof.create("shape", dict(x=240, y=570, w=120, h=90), kind="ellipse", text="Bank", color="green")
        tiles["arrow"] = proof.create("arrow", dict(x=160, y=615, w=80, h=1), label="pays",
                                      **{"from": dict(object=tiles["shape"]), "to": dict(object=bank)})
        tiles["group"] = proof.create("group", cell(3, 2), title="Later", members=[])
        other = proof.call("board.open", root=str(second))["board"]
        box.identities[other] = "<second-board>"
        crowd = many(proof, other, second, shell)

        stack.callback(no_browsers, box)
        link = ("--socket", endpoint, "--board", board, "--no-recent")
        with box.child("viewer", viewer, *link, env=env) as (proc, log):
            proof.window = window = Window(box, display, proc)
            until("live board ready", proc, lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
            window.width, window.height = SCREEN
            window.xdo("windowmove", window.id, 0, 0, "windowsize", "--sync", window.id, *SCREEN, "windowfocus", "--sync", window.id)
            client, = proof.attached("the viewer is the host's one client", [board])
            require({"view.render", "view.snapshot"} <= set(client["serves"]), f"attached as {client}")
            # The second board gets a tab, which the user leaves.
            proof.key("ctrl+shift+o")
            proof.type(second.name)
            quiet(proc)
            proof.key("Return")
            proof.attached("two tabs", [board, other])
            settled(proof)
            window.xdo("key", "ctrl+1")
            proof.view(visible=True)
            window.xdo("mousemove", 2, SCREEN[1] - 2, "key", "Home")
            # The browser's first picture of a page can take some seconds.
            window.capture()
            before = settled(proof)
            before.save(box.out / "window-before.png")
            seen = proof.view(visible=True)

            each_kind(proof, tiles, before)
            several(proof, tiles, bank)
            whole(proof, tiles)
            snapshot(proof, before)
            other_board(proof, other, crowd)

            after = settled(proof)
            after.save(box.out / "window-after.png")
            require(after.tobytes() == before.tobytes(), f"the window changed in {ImageChops.difference(before, after).getbbox()}")
            require(proof.view(visible=True) == seen, "what the user sees changed")
            proof.passed("window_unchanged", pixels=before.width * before.height)
            export(proof, tiles["note"])
            quoted(proof, repo / "cart.rs", tiles["code"])
            window.quit()


def each_kind(proof, tiles, window):
    """Every kind of tile alone, beside what the user's window has there."""
    replies, pairs = {}, []
    for name, id in tiles.items():
        reply, image = proof.render(f"tile-{name}", id)
        rendered(reply, [id])
        require(reply["scale"] == 1, f"{name}: {reply}")
        shown = window.crop(proof.in_window(reply["canvasRect"]))
        # Text can sit a part of a pixel apart, as the window's board starts at a part of one.
        apart = statistics.fmean(ImageStat.Stat(ImageChops.difference(image, shown)).mean)
        require(image.size == shown.size and apart < 6, f"the picture of the {name} is {apart:.1f} off its tile")
        require(colors(image) > 8, f"the picture of the {name} is empty")
        pairs.append((name, image, shown))
        replies[name] = dict(size=image.size, off=round(apart, 2), object=next(o for o in reply["objects"] if o["id"] == id))
    sheet = Image.new("RGB", (2 * W + 60, sum(max(image.height, 20) + 40 for _, image, _ in pairs)), "#555555")
    y = 20
    for name, image, shown in pairs:
        ImageDraw.Draw(sheet).text((20, y - 14), f"{name}: easl render, and the window", fill="white")
        sheet.paste(image, (20, y))
        sheet.paste(shown, (W + 40, y))
        y += max(image.height, 20) + 40
    sheet.save(proof.box.out / "pairs.png")
    proof.passed("each_kind", tiles=replies)


def several(proof, tiles, bank):
    ids = [tiles["note"], tiles["question"]]
    reply, image = proof.render("two", ",".join(ids), "--scale", 2)
    rendered(reply, ids)
    require(image.size == ((2 * W + GAP) * 2, H * 2) and reply["scale"] == 2, f"{reply}")
    area, image = proof.render("area", f"0,0,{4 * W + 3 * GAP},{3 * H + 2 * GAP}")
    rendered(area, [*tiles.values(), bank])
    require(image.size == (4 * W + 3 * GAP, 3 * H + 2 * GAP), f"{area}")
    red, yellow = (255, 0, 0), (0xff, 0xcc, 0x33)
    for (x, y), color in {(2 * (W + GAP) + 100, H + GAP + 60): red, (W + GAP + W // 2, H + GAP + H // 2 + 13): yellow}.items():
        require(all(abs(a - b) <= 2 for a, b in zip(image.getpixel((x, y)), color)), f"the area has {image.getpixel((x, y))} at {x}, {y}")
    without, _ = proof.render("without", f"0,0,{2 * W + GAP},{H}", "--exclude", "terminal")
    require([o["id"] for o in without["objects"]] == [tiles["note"]], f"{without}")
    half, image = proof.render("small", tiles["code"], "--scale", 0.25)
    require(image.size == (W // 4, H // 4) and colors(image) > 8, f"{half}")
    proof.passed("several", two=reply["canvasRect"], area=area["objects"])


def whole(proof, tiles):
    """All that a tile holds, also what is far below its frame."""
    said = {}
    for name, rows in (("long", 300 * 16), ("letter", 80 * 23), ("html", 600)):
        reply, image = proof.render(f"whole-{name}", tiles[name], "--full")
        rendered(reply, [tiles[name]])
        drawn = next(o for o in reply["objects"] if o["id"] == tiles[name])
        require(image.height >= rows and drawn["overflow"]["y"] > 0, f"whole {name}: {drawn}, {image.size}")
        # Its last rows are there, and none between is empty.
        for top in range(30, image.height - 60, 40):
            part = image.crop((60, top, W - 20, top + 40))
            require(name == "html" or colors(part) > 2, f"whole {name} has nothing at {top}")
        said[name] = dict(size=image.size, overflow=drawn["overflow"])
    require([image.getpixel((100, 27 + y)) for y in (100, 300, 500)] == [(255, 0, 0), (0, 0, 255), (0, 255, 0)],
            "the page is not whole, or another tile hides it")
    proof.passed("whole", **said)


def snapshot(proof, window):
    out = proof.box.out / "window-snapshot.png"
    reply = proof.easl("view.snapshot", "--board", proof.board, "--out", out)
    with Image.open(out) as file:
        image = file.convert("RGB")
    require(image.tobytes() == window.tobytes(), f"the snapshot is not the window: {ImageChops.difference(image, window).getbbox()}")
    require(reply["path"] == str(out) and reply["scale"] == 1 and len(reply["objects"]) == len({o["id"] for o in reply["objects"]}) >= 14,
            f"{reply}")
    proof.passed("snapshot", viewport=reply["viewport"], objects=len(reply["objects"]))


def many(proof, board, root, shell):
    """Forty tiles of the kinds that boards have most, for a tab in the background."""
    (root / "cart.rs").write_text(CODE)
    kinds = [lambda n: ("note", dict(markdown=f"# Note {n}\n\n{NOTE}")), lambda n: ("code", dict(path="cart.rs")),
             lambda n: ("terminal", dict(title=f"Shell {n}", cwd=str(root), command=shell)),
             lambda n: ("question", dict(question=f"Ship number {n}?", asker=dict(name="release"), options=[dict(id="a", label="Yes"), dict(id="b", label="No")])),
             lambda n: ("note", dict(markdown=FLOW))]
    return [proof.create(kind, cell(n % 8, n // 8), board=board, **props)
            for n in range(40) for kind, props in [kinds[n % len(kinds)](n)]]


def main_thread_ms(proc):
    """How long the main thread has run."""
    return int(Path(f"/proc/{proc.pid}/task/{proc.pid}/schedstat").read_text().split()[0]) / 1e6


def other_board(proof, board, ids):
    """A board of forty tiles on a tab that the user has left."""
    proc = proof.window.process
    reply, image = proof.render("forty", f"0,0,{8 * (W + GAP)},{5 * (H + GAP)}", board=board)
    rendered(reply, ids)
    # That attached the terminals. The CLI's own start is not in the time.
    took, busy = [], []
    for _ in range(4):
        ran, started = main_thread_ms(proc), time.monotonic()
        reply = proof.call("view.render", board=board, target=reply["canvasRect"])
        took.append(round(time.monotonic() - started, 2))
        busy.append(round(main_thread_ms(proc) - ran, 1))
        rendered(reply, ids)
    require(colors(image) > 100, "the board of forty tiles is empty")
    require(min(took) < 2, f"forty tiles took {took} s")
    require(max(busy) < 50, f"the window's thread was busy for {busy} ms")
    proof.passed("forty_tiles", took_s=took, main_thread_ms=busy, size=image.size)


def export(proof, note):
    """Save as PNG: the tile alone, at twice its size, with round corners."""
    proof.click(note)
    proof.view(selection=[note])
    proof.key("ctrl+shift+e")
    saved = proof.wait("saved picture", lambda: next(proof.box.home.glob("*.png"), None) or require(False, "no file"))
    with Image.open(saved) as file:
        image = file.convert("RGBA")
    shutil.copy(saved, proof.box.out / "saved.png")
    require(image.size == (2 * W, 2 * H), f"the saved picture is {image.size}")
    require(image.getpixel((0, 0))[3] == 0 and image.getpixel((W, H))[3] == 255, "its corners are not clear")
    require(colors(image.convert("RGB")) > 20, "the saved picture is empty")
    proof.passed("saved", file=saved.name, size=image.size)


def quoted(proof, file, code):
    """A note shows the code that it quotes, in the window and for an agent, as the file has it now."""
    note = proof.create("note", dict(cell(0, 3), h=200), markdown="""\
# Prices

```rs file=cart.rs#L8-9 anchor="impl Cart {"
```

```rs file=cart.rs#L12 anchor="match &self.discount {" propose
        match self.discounts.first() {
```
""")
    before = proof.object(note)
    proof.key("Escape", "Escape")
    settled(proof)
    proof.key("Home")
    settled(proof)
    area = proof.in_window(before["frame"])

    def read(image, crop, phrases):
        lines = list(text_lines(image, crop))
        return [words(image, crop, phrase, lines=lines) for phrase in phrases]

    def shows(label, *phrases):
        """Returns where the window shows the first of them."""
        found = proof.wait(label, lambda: read(proof.window.capture(), area, phrases), timeout=30)
        reply, image = proof.render(label.replace(" ", "-"), note)
        rendered(reply, [note])
        read(image, (0, 0, *image.size), phrases)
        return found[0]

    shows("quoted code", "cart.rs:8-9", "the buyer pays", "Proposed change", "match self.discounts.first")
    file.write_text("// Prices.\n\n" + CODE)
    shows("quoted code that moved", "cart.rs:10-11 was L8-9", "the buyer pays", "cart.rs:14 was L12")
    file.write_text("// Prices.\n")
    shows("quoted code that is gone", "stale: lines 8-9 no longer contain", "the buyer pays")
    file.write_text(CODE)
    left, top, right, bottom = shows("quoted code again", "cart.rs:8-9", "the buyer pays")
    require(proof.object(note)["rev"] == before["rev"], "to show the code changed the note")
    proof.window.xdo("mousemove", "--window", proof.window.id, round((left + right) / 2), round((top + bottom) / 2), "click", 1)
    # The board has a tile of that file.
    proof.view(selection=[code])
    proof.passed("quoted_code")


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
               "Agents see the board", dict(ok=False, frames=[], cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
