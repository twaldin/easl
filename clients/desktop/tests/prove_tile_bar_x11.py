#!/usr/bin/env python3
"""Prove on private X11 and easld that the tile bar steps through a board: a click, past both ends, a scroll that one
Back undoes, a scroll that stays with what it began over, the keys back from the work panel, into a group and out of it,
the color of an agent that needs the user, and the card over a hovered tick, also once the board puts another tile there.
It reads the ticks from the screen, and saves a capture of each state."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import re
import signal
import sys
import time

sys.dont_write_bytecode = True

from prove_x11 import (SIGNALS, THEME, Window, card, interrupts, isolate, match, prompt_dock_top, record,
                       require, rpc, save_json, seed, software_display, until)

SOURCE = (Path(__file__).parent.parent / "src/tile_bar.rs").read_text()


def size(name):
    """A size of the bar at 100% chrome text, from src/tile_bar.rs."""
    found = re.search(rf"const {name}: f32 = ([\d.]+);", SOURCE)
    require(found, f"src/tile_bar.rs no longer names {name}")
    return round(float(found[1]))


HEIGHT, OVER_PROMPT, OVER_FOOTER, STRIP, PADDING = map(size, ("HEIGHT", "OVER_PROMPT", "OVER_FOOTER", "STRIP", "PADDING"))
PICTURE = [round(float(side)) for side in re.search(r"const PICTURE: \[f32; 2\] = \[([\d.]+), ([\d.]+)\];", SOURCE).groups()]
CARD = PICTURE[0] + 2 * PADDING + 2
# A tick's height, and that of the current or hovered one, which its dot may cover by a row.
TICK, RAISED = range(10, 11), range(16, 20)
TICK_COLORS = {name: THEME[slot] for name, slot in (
    ("muted", "muted"), ("ink", "ink"), ("working", "accent"), ("blocked", "warning"), ("done", "done"),
    ("ask", "ask"), ("marked", "marked"))}
MEMBERS = ["obj_g0", "obj_g1", "obj_g2"]


def note(id, column, row, title):
    return card(id, "note", (column * 960, row * 680, 900, 600), 2, 1, title=title, markdown=f"# {title}\n\nOne tile.")


def terminal(id, column, row, title):
    return card(id, "terminal", (column * 960, row * 680, 900, 600), 2, 1, title=title, cwd="/", command=["true"])


def tiles():
    """Two groups of three above two more rows of three: in the bar's order, twelve tiles in three sections."""
    return [
        card("obj_group", "group", (-40, -80, 2900, 720), 1, 1, title="Build", members=MEMBERS, padding=40),
        *(note(id, column, 0, f"Grouped {column + 1}") for column, id in enumerate(MEMBERS)),
        card("obj_review", "group", (-40, 804, 2900, 720), 1, 1, title="Review",
             members=["obj_ask", "obj_blocked", "obj_working"], padding=40),
        card("obj_ask", "question", (0, 880, 900, 600), 2, 1, question="Ship it?", status="open", archived=False,
             options=[dict(id="yes", label="Ship"), dict(id="no", label="Wait")]),
        terminal("obj_blocked", 1, 1.3, "Needs approval"),
        terminal("obj_working", 2, 1.3, "Building"),
        terminal("obj_done", 0, 2.3, "Finished"),
        note("obj_marked", 1, 2.3, "Review me"),
        *(note(f"obj_rest{n}", n % 3 if n else 2, 2.3 if not n else 3.3, f"Note {n + 1}") for n in range(4)),
    ]


def grid(count):
    columns = 10 if count <= 100 else 25
    # One terminal, so that the Prompt has somewhere to send to and shows as it does on a board in use.
    return [(terminal if n == count - 1 else note)(f"obj_{n:03}", n % columns, n // columns, f"Tile {n + 1}")
            for n in range(count)]


class Bar:
    """The bar in one viewer's window, as its pixels show it."""

    def __init__(self, box, window):
        self.box, self.window = box, window
        self.hidden_prompt = False
        # What an open work panel takes at the right.
        self.panel = 0

    def wait(self, label, probe):
        return until(label, self.window.process, probe, timeout=30)

    def move(self, x, y):
        self.window.xdo("mousemove", "--window", self.window.id, round(x), round(y))

    def away(self):
        """The pointer off the bar, so that no tick is raised for being hovered."""
        self.move(self.window.width - 3, 60)

    def click(self, at, times=1):
        self.move(*at)
        self.window.xdo("click", "--repeat", times, "--delay", 60, 1)

    def find(self, image):
        """The bar's left, top, right, and bottom, above the Prompt or else above the footer."""
        if self.hidden_prompt:
            bottom = self.window.canvas_height - OVER_FOOTER
        else:
            bottom = prompt_dock_top(image, self.window.canvas_height, image.width - self.panel) - OVER_PROMPT
        top, middle = bottom - HEIGHT, (image.width - self.panel) // 2
        pixels = image.load()
        edge = lambda x, y: match(pixels[x, y], "edge")
        require(edge(middle, top) and edge(middle, bottom - 1) and match(pixels[middle, top + 2], "floating"),
                f"no tile bar from y={top} to {bottom}")
        # A row inside the corners' curve, and above every tick, icon, and word.
        sides = []
        for step in (-1, 1):
            x = middle
            while 0 < x < image.width - 1 and match(pixels[x, top + 7], "floating"):
                x += step
            sides.append(x)
        return sides[0], top, sides[1] + 1, bottom

    def read(self, image=None):
        """The ticks from left to right: each its center, its color, and whether it is raised."""
        image = image or self.window.capture()
        left, top, right, _ = self.find(image)
        pixels, middle = image.load(), top + HEIGHT // 2
        columns = []
        for x in range(left + 1, right - 1):
            at = pixels[x, middle]
            name = next((name for name, color in TICK_COLORS.items()
                         if max(abs(a - b) for a, b in zip(at, color)) <= 1), None)
            if name is None:
                continue
            ends = []
            for step in (-1, 1):
                y = middle
                while abs(y + step - middle) < HEIGHT // 2 and pixels[x, y + step] == at:
                    y += step
                ends.append(y)
            height = ends[1] - ends[0] + 1
            raised = name == "ink" and height in RAISED
            if raised:
                # A raised tick is ink, and its color is in the dot under it.
                dot = pixels[x, top + (HEIGHT + STRIP) // 2 - 2]
                name = next((key for key, color in TICK_COLORS.items() if key != "ink" and
                             max(abs(a - b) for a, b in zip(dot, color)) <= 24), "muted")
            elif height not in TICK or name == "ink":
                continue
            columns.append((x, name, raised))
        ticks = []
        for x, name, raised in columns:
            if ticks and x - ticks[-1][-1][0] == 1:
                ticks[-1].append((x, name, raised))
            else:
                ticks.append([(x, name, raised)])
        return [(run[len(run) // 2][0], run[len(run) // 2][1], run[len(run) // 2][2]) for run in ticks]

    def shows(self, label, count, current=None, colors=None):
        """The ticks once there are `count` and the one at `current`, or none, is raised."""
        def probe():
            ticks = self.read()
            require(len(ticks) == count, f"{len(ticks)} ticks, not {count}")
            raised = [index for index, tick in enumerate(ticks) if tick[2]]
            require(raised == ([] if current is None else [current]), f"raised {raised}, not {current}")
            for index, color in (colors or {}).items():
                require(ticks[index][1] == color, f"tick {index} is {ticks[index][1]}, not {color}")
            return ticks
        return self.wait(label, probe)

    def middle(self):
        _, top, *_ = self.find(self.window.capture())
        return top + HEIGHT // 2

    def pick(self, index):
        x = self.read()[index][0]
        self.click((x, self.middle()))
        self.away()

    def button(self, which):
        """Presses the previous or the next button, found by the ticks beside it."""
        ticks = self.read()
        # Past the gap from the strip to the button, and half the button.
        x = ticks[0][0] - 23 if which == "previous" else ticks[-1][0] + 23
        self.click((x, self.middle()))
        self.away()

    def hover(self, index):
        """The height of the card over the tick at `index`, once it stands."""
        # The card's shadow falls on the bar, so the bar is found before the card stands.
        _, top, *_ = self.find(self.window.capture())
        x = self.read()[index][0]
        self.move(x, top + HEIGHT // 2)

        def probe():
            image = self.window.capture()
            column = min(max(x - CARD // 2, PADDING), image.width - CARD - PADDING) + 4
            # Above the curve of the bottom corners.
            pixels, y = image.load(), top - PADDING - 6
            bottom = y
            while y > 0 and (match(pixels[column, y], "floating") or match(pixels[column, y], "edge")):
                y -= 1
            require(bottom - y > 30, "no card over the hovered tick")
            return bottom - y
        return self.wait(f"the card over tick {index}", probe)

    def shot(self, name):
        self.window.capture().save(self.box.out / f"{name}.png")


def journey(box, viewer, easld, receipt, save):
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    config = box.home / "desktop-config"
    config.mkdir()
    settings = dict(tileBar=True, promptBar="always", footer="full", serveAgents=False)
    save_json(config / "settings.json", settings)
    os.environ.clear()
    os.environ.update(box.env)
    boards = {}
    for name, cards in (("main", tiles()), ("hundred", grid(100)), ("five_hundred", grid(500))):
        root = box.scratch / name
        root.mkdir()
        boards[name] = root, seed(box.home, root, cards)
    endpoint = box.home / "s"

    def case(name, **facts):
        receipt["cases"][name] = facts
        save()

    with box.daemon("easld", easld, endpoint), ExitStack() as stack:
        display, env = software_display(box, stack)
        env = dict(env, EASL_DESKTOP_CONFIG_DIR=str(config), SHELL="/bin/sh")

        def launch(name):
            root, board = boards[name]
            rpc(endpoint, "board.open", root=str(root))
            process, log = stack.enter_context(box.child(f"viewer-{name}", viewer, "--socket", endpoint, "--board",
                                                         board, "--no-recent", env=env))
            bar = Bar(box, Window(box, display, process))
            bar.wait("board", lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
            bar.away()
            return bar, board

        def quit(bar):
            bar.window.quit()

        bar, board_id = launch("main")

        def report(tile, state, **extra):
            rpc(endpoint, "agent.report", tile=tile, kind="fixture", state=state, **extra)

        try:
            ticks = bar.shows("the bar", 12, colors={3: "ask", 4: "muted", 5: "muted"})
            bar.shot("12-none-current")
            require([b[0] - a[0] for a, b in zip(ticks, ticks[1:])] == [10, 10, 18, 10, 10, 18, 10, 10, 10, 10, 10],
                    f"not three sections: {[tick[0] for tick in ticks]}")
            bar.shot("three-sections")
            case("none_current", centers=[tick[0] for tick in ticks])

            bar.pick(2)
            bar.shows("a click goes to its tile", 12, current=2)
            bar.shot("12-third-current")
            bar.hover(5)
            bar.shot("12-third-current-6th-hovered")
            bar.away()
            bar.pick(11)
            bar.shows("the last tile", 12, current=11)
            bar.button("next")
            bar.shows("next goes round to the first", 12, current=0)
            bar.button("previous")
            bar.shows("previous goes round to the last", 12, current=11)
            case("click_and_wrap")

            bar.pick(0)
            bar.shows("the first tile", 12, current=0)
            bar.move(bar.read()[5][0], bar.middle())
            bar.window.xdo("click", "--repeat", 4, "--delay", 80, 5)
            bar.away()
            bar.shows("four notches are four tiles", 12, current=4)
            bar.window.xdo("key", "ctrl+bracketleft")
            bar.shows("one Back goes where the scrolling began", 12, current=0)
            case("scroll_then_back")

            over, board = (ticks[5][0], bar.middle()), (bar.window.width // 2, 200)

            def turn(*places):
                """One turn of the wheel: a notch down at each of `places`."""
                time.sleep(.4)
                bar.window.xdo(*(part for at in places for part in ("mousemove", "--window", bar.window.id, *at, "click", 5)))
                bar.away()
                time.sleep(.5)

            turn(over, board, board)
            bar.shows("a scroll that began over the bar steps on past it", 12, current=3)
            turn(board, over, over)
            bar.shows("a scroll that began over the board leaves the bar", 12, current=3)
            case("scroll_keeps_its_owner")

            # A step, a pan, and a step, faster than the second that a run of scrolling may pause.
            time.sleep(.4)
            wheel = "mousemove", "--window", bar.window.id, *over, "click", 5
            bar.window.xdo(*wheel, "mousemove", "--window", bar.window.id, *board, "keydown", "space", "mousedown", 1,
                           "mousemove", "--window", bar.window.id, board[0] + 60, board[1] + 40, "mouseup", 1, "keyup", "space", *wheel)
            bar.away()
            bar.shows("a step on each side of a pan", 12, current=5)
            bar.window.xdo("key", "ctrl+bracketleft")
            bar.shows("one Back stops where the board was panned", 12, current=4)
            case("back_to_a_pan")

            bar.pick(0)
            bar.shows("the first tile again", 12, current=0)
            bar.window.xdo("key", "h")
            bar.panel = 380
            x = bar.shows("the bar beside the work panel", 12, current=0)[5][0]
            bar.move(x, over[1])
            bar.window.xdo("click", 5)
            bar.move(3, 60)
            bar.shows("a step while the work panel has the keys", 12, current=1)
            bar.window.xdo("key", "Tab")
            bar.shows("Tab goes on from the tile that a scroll went to", 12, current=2)
            bar.shot("keys-from-the-work-panel")
            # Tab opened the note's text, which Escape leaves.
            bar.window.xdo("key", "Escape", "h")
            bar.panel = 0
            bar.shows("the bar without the work panel", 12, current=2)
            case("keys_from_the_work_panel")

            bar.pick(0)
            bar.shows("the first tile, with the whole window", 12, current=0)
            # The card's title is at its left, in the line above its last. The bar is found before the card stands.
            left = max(ticks[1][0] - CARD // 2, PADDING) + 1 + PADDING
            bottom = bar.find(bar.window.capture())[1] - 2 * PADDING - 1 - 16

            def title():
                return bar.window.capture().crop((left, bottom - 16, left + 120, bottom)).tobytes()

            bar.hover(1)
            before = title()
            bar.shot("preview-before-a-move")
            rpc(endpoint, "object.update", board=board_id, id="obj_g1", frame=dict(x=2880))

            def other():
                now = title()
                require(now != before, "the card is of a tile whose tick went elsewhere")
                return now

            moved = bar.wait("the tile that the board put under the pointer", other)
            bar.shot("preview-after-a-move")
            bar.away()
            bar.hover(1)
            require(title() == moved, "the card was not of the tick under the pointer")
            bar.away()
            rpc(endpoint, "object.update", board=board_id, id="obj_g1", frame=dict(x=960))
            bar.pick(0)
            bar.shows("the first tile once more", 12, current=0)
            case("preview_after_a_move")

            report("obj_working", "working")
            report("obj_done", "working")
            bar.shows("working agents", 12, current=0, colors={4: "muted", 5: "working", 6: "working"})
            report("obj_done", "idle", final="Ready")
            report("obj_blocked", "blocked", message="Approve the change")
            rpc(endpoint, "view.attention", id="obj_marked", message="Look at this")
            colors = {3: "ask", 4: "blocked", 5: "working", 6: "done", 7: "marked", 8: "muted"}
            bar.shows("an agent that needs the user colors its tick", 12, current=0, colors=colors)
            bar.shot("tick-colors")
            case("tick_colors", colors=colors)

            bar.window.xdo("key", "Escape", "ctrl+9")
            card_height = bar.hover(9)
            require(card_height > PICTURE[1], f"the card has no picture: {card_height} px high")
            bar.shot("preview-picture")
            case("hover_picture", height=card_height)

            # A tile made far off the view after it zoomed in was never drawn, so it has no picture.
            bar.away()
            bar.pick(0)
            far = rpc(endpoint, "object.create", board=board_id, type="note", overlap="allow",
                      frame=dict(x=0, y=60000, w=900, h=600), props=dict(title="Far away", markdown="Never drawn."))
            bar.shows("the new tile", 13, current=0)
            card_height = bar.hover(12)
            require(card_height < PICTURE[1], f"a tile never drawn has a picture: {card_height} px high")
            bar.shot("preview-no-picture")
            case("hover_text", height=card_height)

            bar.away()
            rpc(endpoint, "object.delete", board=board_id, id=far["object"]["id"])
            bar.shows("the far tile is gone", 12, current=0)
            bar.window.xdo("key", "Escape", "ctrl+9")

            def edge():
                """The group's top edge: the highest long line under the toolbar."""
                image = bar.window.capture()
                for y in range(56, bar.find(image)[1]):
                    drawn = [x for x in range(image.width) if match(image.getpixel((x, y)), "edge")]
                    if len(drawn) > 200:
                        return (drawn[0] + drawn[-1]) / 2, y
                raise AssertionError("the group does not show")

            def fitted():
                first = edge()
                time.sleep(.3)
                require(edge() == first, "the board is still moving")
                return first

            middle, top = bar.wait("the fitted board", fitted)
            # In the group's title band, which is 5 px at this zoom.
            bar.click((middle, top + 3), times=2)
            bar.away()
            bar.shows("only the entered group's tiles", 3)
            bar.shot("entered-group")
            left, *_ = bar.find(bar.window.capture())
            bar.click((left + 24, bar.middle()))
            bar.away()
            bar.shows("the whole board again", 12)
            case("group")

            bar.window.xdo("key", "Escape")
            save_json(config / "settings.json", dict(settings, promptBar="auto"))
            bar.hidden_prompt = True
            bar.shows("the bar above the footer", 12, colors=colors)
            bar.shot("prompt-bar-hidden")
            case("prompt_hidden")

            save_json(config / "settings.json", settings)
            bar.hidden_prompt = False
            bar.shows("the bar above the Prompt", 12)
            bar.pick(2)
            bar.shows("the third tile again", 12, current=2)
            bar.window.xdo("windowsize", "--sync", bar.window.id, 400, 420)
            bar.window.width, bar.window.height, bar.window.canvas_height = 400, 420, 420 - 44

            def narrow():
                left, _, right, _ = bar.find(bar.window.capture())
                require(left >= 0 and right <= 400, f"the bar is outside the window: {left} to {right}")
                return right - left

            width = bar.wait("the bar in a small window", narrow)
            bar.shot("narrow")
            case("smallest_window", bar_width=width)
        except AssertionError:
            bar.shot("failed")
            raise
        quit(bar)

        for name, shot, count in (("hundred", "100-tiles", 100), ("five_hundred", "500-tiles", 500)):
            bar, _ = launch(name)
            try:
                def wide():
                    left, _, right, _ = bar.find(bar.window.capture())
                    require(right - left <= 760, f"the bar is {right - left} px wide")
                    return left, right

                left, right = bar.wait("the bar", wide)
                bar.click((left + 21, bar.middle()))
                bar.away()

                def last():
                    image = bar.window.capture()
                    ink = [x for x, _, raised in bar.read(image) if raised]
                    require(len(ink) == 1 and ink[0] > (left + right) // 2, f"previous did not reach the last: {ink}")

                bar.wait("previous reaches the last tile", last)
                bar.shot(shot)
                case(shot, tiles=count, width=right - left)
            except AssertionError:
                bar.shot("failed")
                raise
            quit(bar)

        save_json(config / "settings.json", dict(settings, tileBar=False))
        bar, _ = launch("main")

        def gone():
            try:
                bar.find(bar.window.capture())
            except AssertionError:
                return
            raise AssertionError("the bar shows with tileBar off")

        bar.wait("no bar with the setting off", gone)
        case("off")
        quit(bar)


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
        record(args, journey, "the tile bar on private X11", dict(ok=False, cases={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
