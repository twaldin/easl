#!/usr/bin/env python3
"""Prove M6 desktop shortcuts against a synthetic Git board on private easld and Xvfb."""

import argparse
from contextlib import ExitStack
from pathlib import Path
import signal
import sys
import time

sys.dont_write_bytecode = True

from prove_attention_x11 import AttentionWire
from prove_x11 import (
    LiveWire, PerfBoard, SIGNALS, Window, active_tab, bright_pixels, canvas_outline, card,
    changes_git, code_source_line, drawer_state, frame, interrupts, isolate, match, quiet, record,
    require, rpc, scrimmed, seed, sha256, software_display, switcher_state, tab_chips, terminal_damage, until,
    walkthrough_dock_top,
)


BACK = "obj_M6Back"
FRONT = "obj_M6Front"
CARDS = (
    card(BACK, "note", (0, 0, 300, 176), 1, 1, title="Cobalt ledger", markdown="The original back note."),
    card(FRONT, "note", (132, 112, 300, 176), 2, 1, title="Juniper agenda", markdown="The original front note."),
)
READS = {"events.subscribe", "board.get", "board.list", "object.get", "code.preview",
         "changes.preview", "code.validate_location"}
HIDE = "ctrl+alt+y"


def make_repo(box, root):
    root.mkdir()
    diffed = root / "diffed.txt"

    def source(*edits):
        diffed.write_text("".join(code_source_line(n + (512 if n in edits else 0)) + "\n"
                                  for n in range(1, 31)), encoding="utf-8")

    source()
    (root / "source.txt").write_text("".join(f"row_{n} = {n}\n" for n in range(1, 21)), encoding="utf-8")
    changes_git(box, root, "init", "-q", "--initial-branch=main")
    changes_git(box, root, "add", ".")
    changes_git(box, root, "commit", "-qm", "Initial source")
    changes_git(box, root, "checkout", "-qb", "release-base")
    source(2)
    changes_git(box, root, "commit", "-qam", "Default branch change")
    changes_git(box, root, "update-ref", "refs/remotes/origin/release-base", "HEAD")
    changes_git(box, root, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/release-base")
    changes_git(box, root, "checkout", "-qb", "feature")
    source(2, 5)
    changes_git(box, root, "commit", "-qam", "Feature change")
    source(2, 5, 10)


def screen_rect(tile, camera):
    zoom, dx, dy = camera
    x, y, w, h = (tile["frame"][key] for key in "xywh")
    return tuple(map(round, (dx + x * zoom, dy + y * zoom, w * zoom, h * zoom)))


def selection_at(image, rect):
    x, y, w, _ = rect
    return all(any(match(image.getpixel((px, py)), "selected") for py in range(y - 2, y + 3))
               for px in (x + w // 4, x + w // 3))


def replies(wire: LiveWire, method, tile):
    pending = set()
    for conn, kind, payload in wire.records():
        if kind == "request" and payload["method"] == method and payload["params"].get("id") == tile:
            pending.add((conn, payload["id"]))
        if kind == "reply" and (key := (conn, payload["id"])) in pending:
            pending.remove(key)
            yield payload


def journey(box, viewer, easld, receipt, save):
    root = box.scratch / "M6-Git"
    make_repo(box, root)
    board = seed(box.home, root / ".git", CARDS, stored_root=str(root))
    box.identities[board] = "<m6-board>"
    host = box.scratch / "m6-host.sock"
    receipt["executables"] = {name: sha256(path) for name, path in (("viewer", viewer), ("easld", easld))}
    with ExitStack() as stack:
        display, env = software_display(box, stack)
        stack.enter_context(box.daemon("m6-easld", easld, host))
        require(rpc(host, "system.ping") == dict(version=2, app="easl"), "wrong private daemon")
        require(rpc(host, "board.open", root=str(root))["board"] == board, "wrong private Git board")
        wire = AttentionWire(box.scratch / "m6-viewer.sock", host).start(box, stack)
        proc, _ = stack.enter_context(box.child("m6-viewer", viewer, "--socket", wire.path,
                                                  "--board", board, "--no-recent", env=env))
        window = Window(box, display, proc)
        replay = Replay(box, window, wire, host, board, receipt, save)
        replay.stacking()
        replay.chrome()
        replay.git_actions(root)
        replay.needs_you()
        replay.non_git_review()
        window.quit()


class Replay:
    def __init__(self, box, window, wire, host, board, receipt, save):
        self.box, self.window, self.wire, self.host, self.board = box, window, wire, host, board
        self.receipt, self.save = receipt, save
        self.camera = PerfBoard(CARDS).fit(window)
        require(self.camera[0] == 1, "stacking fixture did not fit at actual size")

    def snapshot(self):
        return rpc(self.host, "board.get", board=self.board)

    def notes(self):
        return {o["id"]: o for o in self.snapshot()["objects"] if o["id"] in (BACK, FRONT)}

    def press(self, *keys):
        self.window.xdo("key", "--delay", 45, *keys)

    def type(self, text):
        self.window.xdo("type", "--clearmodifiers", text)

    def click(self, point):
        self.window.xdo("mousemove", "--window", self.window.id, *point, "click", 1)

    def drag(self, start, end):
        move = ("mousemove", "--window", self.window.id)
        self.window.xdo(*move, *start, "mousedown", 1, "sleep", ".08", *move, *end, "sleep", ".08", "mouseup", 1)

    def shot(self, label, check, action=None):
        start = time.monotonic()
        if action is not None:
            action()
        try:
            image = frame(self.window, self.receipt, label, check, start)
        except AssertionError:
            if self.window.process.poll() is None:
                self.window.capture().save(self.box.out / f"failed-{label}.png")
            raise
        self.save()
        return image

    def no_writes(self, start, before):
        quiet(self.window.process)
        require(self.snapshot() == before, "navigation changed the private board")
        methods = [p["method"] for _, k, p in self.wire.records()[start:] if k == "request"]
        require(set(methods) <= READS, f"navigation sent unexpected requests: {methods}")
        return methods

    def chrome_pixels(self, image, hidden):
        window = self.window
        tab_count = len(list(tab_chips(window, image)))
        if hidden:
            require(not tab_count and match(image.getpixel((4, window.height - 4)), "background"),
                    "hidden chrome still paints a footer or a tab")
            for y in (window.canvas_height - 9, window.height - 9):
                require(match(image.getpixel((22, y)), "background"), f"hidden chrome still paints dock at y={y}")
            return dict(chrome_hidden=True, tabs=0)
        dock = walkthrough_dock_top(image, window.canvas_height)
        return dict(chrome_hidden=False, dock_top=dock, active_tab=active_tab(window, image), tabs=tab_count)

    def note_pixels(self, image, *, top=FRONT, selected=(), tiles=CARDS):
        rects = {tile["id"]: screen_rect(tile, self.camera) for tile in tiles}
        a, b = (rects[key] for key in (BACK, FRONT))
        ax, ay, aw, _ = a
        bx, by, bw, _ = b
        overlap = (bx + round(144 * self.camera[0]), by + 5)
        for point, color in (((ax + aw - 28, ay + 5), "header"),
                             ((bx + bw - 24, by + 5), "header"),
                             (overlap, "header" if top == FRONT else "body")):
            require(match(image.getpixel(point), color), f"expected {color} at {point}, got {image.getpixel(point)}")
        for key, (x, y, w, h) in rects.items():
            # The front note's upper-left edge is occluded when the back note is on top.
            if key == FRONT and top == BACK:
                x, w = ax + aw + 5, bx + bw - (ax + aw + 5)
            require(selection_at(image, (x, y, w, h)) == (key in selected), f"wrong selection at {key}")
            color = "selected" if key in selected else "edge"
            right = x + w - 1
            require(any(match(image.getpixel((px, y + 37)), color) for px in range(right - 1, right + 2)),
                    f"wrong projected right edge for {key} at {(right, y + 37)}")
        return dict(overlap=overlap, overlap_rgb=image.getpixel(overlap), top=top, selected=list(selected), rects=rects)

    def stacking(self):
        a, b = (screen_rect(tile, self.camera) for tile in CARDS)
        self.shot("01-stacking-before", self.note_pixels)
        overlap = (b[0] + b[2] // 4, b[1] + 40)
        self.shot("02-overlap-picks-front", lambda im: self.note_pixels(im, selected=(FRONT,)),
                  lambda: self.click(overlap))
        before = self.snapshot()
        trace = len(self.wire.records())
        self.press("Escape", "ctrl+shift+bracketleft", "ctrl+shift+bracketright")
        self.receipt["unselected_reorder_requests"] = self.no_writes(trace, before)
        self.shot("03-back-selected", lambda im: self.note_pixels(im, selected=(BACK,)),
                  lambda: self.click((a[0] + 25, a[1] + 55)))
        original = self.notes()

        steps = (("04-bring-to-front", "ctrl+shift+bracketright", BACK),
                 ("05-undo-bring", "ctrl+z", FRONT),
                 ("06-redo-bring", "ctrl+shift+z", BACK),
                 ("07-send-to-back", "ctrl+shift+bracketleft", FRONT),
                 ("08-undo-send", "ctrl+z", BACK),
                 ("09-redo-send", "ctrl+shift+z", FRONT))
        for label, key, top in steps:
            stacking = key.endswith(("bracketright", "bracketleft"))
            if stacking and top == FRONT:
                self.click((a[0] + 25, a[1] + 55))
            prior = self.snapshot() if stacking else None
            trace = len(self.wire.records())
            self.press(key)
            other = FRONT if top == BACK else BACK

            def order():
                notes = self.notes()
                require(notes[top]["z"] > notes[other]["z"], f"{label}: host z order did not change")
                require(all(notes[k][f] == original[k][f] for k in notes for f in ("frame", "props")),
                        "stacking changed note contents or geometry")
                return {k: o["z"] for k, o in notes.items()}

            self.receipt.setdefault("z_order", {})[label] = until(label, self.window.process, order)
            if prior is not None:
                rev = next(o["rev"] for o in prior["objects"] if o["id"] == BACK)
                writes = [p["params"] for _, k, p in self.wire.records()[trace:]
                          if k == "request" and p["method"] == "object.update"]
                require(len(writes) == 1 and all(writes[0].get(k) == v for k, v in
                        dict(board=self.board, opening=prior["opening"], id=BACK, rev=rev).items()),
                        f"{label}: viewer did not guard the selected object's z write")
            self.press("Escape")
            self.shot(label, lambda im: self.note_pixels(im, top=top))

    def chrome(self):
        win = self.window
        original = self.camera
        before, start = self.snapshot(), len(self.wire.records())

        def coach(image, hidden, **notes):
            return dict(self.chrome_pixels(image, hidden), **self.note_pixels(image, **notes))

        self.shot("10-chrome-before", lambda im: coach(im, False))
        self.shot("11-chrome-hidden", lambda im: coach(im, True), lambda: self.press(HIDE))
        a, b = (screen_rect(tile, self.camera) for tile in CARDS)
        self.shot("12-hidden-marquee", lambda im: coach(im, True, selected=(BACK, FRONT)),
                  lambda: self.drag((a[0] - 12, a[1] - 12), (b[0] + b[2] + 12, b[1] + b[3] + 12)))
        self.click((36, 36))
        drop = win.height - 24 - (b[1] + b[3])
        zoom, x, y = original
        self.camera = (zoom, x, y + drop)
        self.shot("13-hidden-pan-into-footer", lambda im: coach(im, True),
                  lambda: win.drag((780, 280), (780, 280 + drop)))
        bx, by, bw, bh = screen_rect(CARDS[1], self.camera)
        click = (bx + bw // 2, by + bh - 9)
        require(click[1] > win.canvas_height, "hidden hit did not exercise the reclaimed footer")
        self.shot("14-hidden-pick-in-former-footer", lambda im: coach(im, True, selected=(FRONT,)),
                  lambda: self.click(click))
        self.receipt["chrome_and_selection_requests"] = self.no_writes(start, before)

        self.resize_note("15-hidden-resize-in-former-footer", hidden=True)
        self.zoom_note("16-hidden-pointer-zoom", (win.width - 170, win.height - 26), hidden=True)
        self.shot("17-chrome-restored-with-zoom", lambda im: self.chrome_pixels(im, False), lambda: self.press(HIDE))
        self.camera = original
        self.shot("18-restored-home", lambda im: coach(im, False), lambda: self.press("Home"))
        self.shot("18a-restored-select", lambda im: coach(im, False, selected=(FRONT,)),
                  lambda: self.click((b[0] + b[2] // 2, b[1] + b[3] - 9)))
        self.resize_note("18b-restored-resize", hidden=False)
        self.zoom_note("18c-restored-pointer-zoom", (win.width - 170, 220), hidden=False)
        self.camera = original
        self.shot("18d-restored-home-again", lambda im: coach(im, False), lambda: self.press("Home"))
        start, before = len(self.wire.records()), self.snapshot()
        self.shot("19-restored-marquee", lambda im: coach(im, False, selected=(BACK, FRONT)),
                  lambda: self.drag((a[0] - 12, a[1] - 12), (b[0] + b[2] + 12, b[1] + b[3] + 12)))
        self.press("Escape")
        with terminal_damage(win) as drain:
            self.shot("20-hidden-for-go-to", lambda im: coach(im, True), lambda: self.press(HIDE))
            quiet(win.process)
            drain()
            time.sleep(.5)
            require(drain() == 0, "quiet hidden canvas produced XDamage")
        self.shot("21-hidden-go-to", lambda im: self.picker(im, 2), lambda: self.press("ctrl+p"))
        self.shot("22-hidden-go-to-narrowed", lambda im: self.picker(im, 1), lambda: self.type("Cobalt ledger"))

        def goto_landed(im, hidden=True):
            chrome = self.chrome_pixels(im, hidden)
            outline = canvas_outline(im, win.width, win.height if hidden else win.canvas_height)
            require(outline is not None and abs(outline[2] - outline[0] - a[2]) <= 4,
                    f"Go to did not select the note at actual size: {outline}")
            return dict(chrome, selection=outline)

        self.shot("23-hidden-go-to-landing", goto_landed, lambda: self.press("Return"))
        self.receipt["hidden_go_to_requests"] = self.no_writes(start, before)
        self.shot("24-chrome-restored-with-escape", lambda im: goto_landed(im, False), lambda: self.press("Escape"))

    def resize_note(self, label, *, hidden):
        win = self.window
        bx, by, bw, bh = screen_rect(CARDS[1], self.camera)
        handle = (bx + bw, by + bh)
        delta = (24, 12)
        self.drag(handle, (handle[0] + delta[0], handle[1] + delta[1]))
        want = dict(CARDS[1]["frame"], w=bw + delta[0], h=bh + delta[1])

        def resized():
            note = self.notes()[FRONT]
            require(all(abs(note["frame"][key] - value) < .001 for key, value in want.items()),
                    f"{label} saved {note['frame']}, expected {want}")
            return note

        note = until(label, win.process, resized)

        def see_resize(image):
            x, y, w, h = screen_rect(note, self.camera)
            require(any(match(image.getpixel((x + w - 20, py)), "selected") for py in range(y + h - 3, y + h + 3)),
                    "resized bottom edge is not painted at the new bounds")
            return dict(self.chrome_pixels(image, hidden), frame=note["frame"],
                        **self.note_pixels(image, selected=(FRONT,), tiles=(CARDS[0], note)))

        self.shot(label, see_resize)
        self.press("ctrl+z")
        if hidden:
            self.click((36, 36))
        else:
            self.press("Escape")

        def undone():
            require(self.notes()[FRONT]["frame"] == CARDS[1]["frame"], "resize was not undone")

        until("restore original note size", win.process, undone)

    def zoom_note(self, label, anchor, *, hidden):
        win = self.window
        _, x, y = self.camera
        ax, ay = anchor
        self.camera = (.5, (x + ax) / 2, (y + ay) / 2)
        self.shot(label, lambda im: dict(self.chrome_pixels(im, hidden), anchor=anchor, **self.note_pixels(im)),
                  lambda: win.xdo("mousemove", "--window", win.id, *anchor,
                                  "keydown", "Control_L", "click", 5, "keyup", "Control_L"))

    def picker(self, image, rows):
        state = switcher_state(self.window, image)
        require(state and len(state["rows"]) == rows and state["focused"] == 0,
                f"Ctrl+P did not show {rows} destination rows: {state}")
        return state

    def dialog(self, image):
        require(scrimmed(self.window, image), "expected a modal prompt over the canvas")
        x = self.window.width // 2
        for y in range(65, 160):
            if not match(image.getpixel((x + 170, y)), "panel"):
                continue
            if bright_pixels(image, (x - 220, y, x, y + 19)) >= 12:
                return dict(heading_ink=bright_pixels(image, (x - 220, y, x, y + 19)))
        raise AssertionError("expected a visible file or base-ref prompt")

    def tile(self, kind, accept):
        tiles = [o for o in self.snapshot()["objects"] if o["type"] == kind and accept(o["props"])]
        require(len(tiles) == 1, f"wanted one matching {kind} tile, found {len(tiles)}")
        return tiles[0]

    def changed_source(self, tile, added, removed):
        for reply in replies(self.wire, "changes.preview", tile["id"]):
            if reply["ok"]:
                lines = reply["result"]["lines"]
                plus = [row for row in lines if row.startswith("+#")]
                minus = [row for row in lines if row.startswith("-#")]
                require(plus == ["+" + code_source_line(n) for n in added]
                        and minus == ["-" + code_source_line(n) for n in removed],
                        f"host returned the wrong review diff: {plus}, {minus}")
                return dict(added_lines=added, removed_lines=removed)
        raise AssertionError("viewer has not received a successful live changes.preview")

    def selected_tile(self, image, tile):
        window = self.window
        rect = canvas_outline(image, window.width, window.canvas_height)
        require(rect is not None, f"no selected {tile['type']} tile")
        x, y, right, bottom = rect
        w, h = tile["frame"]["w"], tile["frame"]["h"]
        # Creation should reveal the tile at 100% after the earlier Go to at actual size.
        require(abs(right - x - w) < 6 and abs(bottom - y - h) < 6,
                f"selected {tile['type']} bounds {rect} do not match the host frame {w}x{h}")
        require(bright_pixels(image, (x + 8, y + 4, right - 16, y + 22)) >= 12, "selected tile title is blank")
        return rect

    def diff_pixels(self, image, tile):
        left, top, right, bottom = self.selected_tile(image, tile)
        points = {}
        for color in ("diff_added", "diff_removed"):
            x = right - 18
            rows = [y for y in range(top + 45, bottom - 2) if match(image.getpixel((x, y)), color)]
            require(len(rows) >= 8, f"no visible {color} row")
            points[color] = (left + 70, rows[0] + 7)
        return points

    def code_pixels(self, image, tile, lines, contents=None):
        left, top, right, bottom = self.selected_tile(image, tile)
        for reply in replies(self.wire, "code.preview", tile["id"]):
            if not reply["ok"]:
                continue
            result = reply["result"]
            if (result.get("highlightStart"), result.get("highlightEnd")) != lines:
                continue
            require(result["lines"] and not result["binary"], "code preview did not return text")
            if contents is not None:
                i = lines[0] - result["startLine"]
                require(i >= 0 and result["lines"][i:i + len(contents)] == contents, "wrong highlighted source text")
            ink = bright_pixels(image, (left + 10, top + 48, right - 12, bottom - 8))
            require(ink >= 80, "live code tile has no source ink")
            marks = [y for y in range(top + 45, bottom - 2) if match(image.getpixel((right - 18, y)), "focus")]
            require(len(marks) == 16 * (lines[1] - lines[0] + 1), f"wrong visible highlighted Code rows: {len(marks)} px")
            return dict(range=lines, source_ink=ink, highlighted_pixels=len(marks))
        raise AssertionError(f"viewer has not received a live preview for range {lines}")

    def git_actions(self, root):
        proc = self.window.process
        self.press("ctrl+shift+r")
        worktree = until("Review Changes created a working tree diff", proc,
                         lambda: self.tile("changes", lambda p: p.get("base", "HEAD").lower() == "head"))

        def review(image):
            return dict(self.changed_source(worktree, [522], [10]), **self.diff_pixels(image, worktree))

        self.shot("25-review-working-tree", review)
        before = self.snapshot()
        self.press("Escape")
        self.shot("26-review-reuses-working-tree", review, lambda: self.press("ctrl+shift+r"))
        require(self.snapshot()["objects"] == before["objects"], "repeat review wrote another tile")
        point = self.receipt["frames"]["26-review-reuses-working-tree"]["diff_added"]
        self.click(point)
        diff_code = until("added diff row opened Code", proc,
                          lambda: self.tile("code", lambda p: root / p["path"] == root / "diffed.txt"))
        self.shot("27-added-row-opens-code", lambda im: self.code_pixels(im, diff_code, (10, 10), [code_source_line(522)]))

        self.shot("28-review-branch-prompt", self.dialog, lambda: self.press("ctrl+alt+super+r"))
        self.press("Return")
        branch = until("Review Branch created a default-branch diff", proc,
                       lambda: self.tile("changes", lambda p: p.get("base") == "merge-base"))
        self.shot("29-review-host-default-branch", lambda im: dict(self.changed_source(branch, [517, 522], [5, 10]),
                                                                  **self.diff_pixels(im, branch)))
        self.shot("30-open-code-prompt", self.dialog, lambda: self.press("ctrl+alt+o"))
        self.type("source.txt:7-9")
        self.press("Return")
        source = until("Open Code created a host file tile", proc,
                       lambda: self.tile("code", lambda p: root / p["path"] == root / "source.txt"))
        require(source["props"]["range"] == dict(start=7, end=9), f"wrong persisted code range: {source['props']}")
        expected = [f"row_{n} = {n}" for n in range(7, 10)]
        self.shot("31-open-code-range", lambda im: self.code_pixels(im, source, (7, 9), expected))
        before = self.snapshot()
        self.press("Escape")
        self.shot("32-repeat-code-prompt", self.dialog, lambda: self.press("ctrl+alt+o"))
        self.type("source.txt:7-9")
        self.shot("33-reuse-code-range", lambda im: self.code_pixels(im, source, (7, 9), expected),
                  lambda: self.press("Return"))
        require(self.snapshot()["objects"] == before["objects"], "repeat Open Code did not reuse the existing code tile")
        self.shot("33a-typed-base-prompt", self.dialog, lambda: self.press("ctrl+alt+super+r"))
        self.type("main")
        self.press("Return")
        explicit = until("Review Branch used the typed ref", proc,
                         lambda: self.tile("changes", lambda p: p.get("base") == "main"))
        self.shot("33b-review-typed-base", lambda im: dict(self.changed_source(explicit, [514, 517, 522], [2, 5, 10]),
                                                        **self.diff_pixels(im, explicit)))
        self.press("ctrl+alt+super+r")
        self.type("missing-m6-ref")
        self.press("Return")
        self.review_notice("33c-missing-ref", "missing-m6-ref", 'unknown commit "missing-m6-ref"')

    def review_notice(self, label, base, message):
        tile = until(label, self.window.process, lambda: self.tile("changes", lambda p: p.get("base") == base))

        def notice(image):
            left, top, right, _ = self.selected_tile(image, tile)
            require(any(rep.get("error", {}).get("message") == message
                        for rep in replies(self.wire, "changes.preview", tile["id"])),
                    f"host did not refuse the diff: {message}")
            require(bright_pixels(image, (left + 8, top + 27, right - 8, top + 48)) >= 16,
                    "no refusal text inside the Changes tile")
            return dict(notice=message)

        self.shot(label, notice)

    def non_git_review(self):
        root = self.box.scratch / "M6-No-Git"
        root.mkdir()
        self.board = rpc(self.host, "board.open", root=str(root))["board"]
        self.press("Escape", HIDE, "ctrl+shift+o")
        self.type(root.name)
        self.shot("36-non-git-board-picker", lambda im: self.picker(im, 1))
        self.press("Return")

        def active(image):
            state = self.chrome_pixels(image, False)
            chips = list(tab_chips(self.window, image))
            require(len(chips) == 2 and state["active_tab"][0] == chips[1][1],
                    "non-Git board did not become active")
            return state

        self.shot("37-non-git-board-active", active)
        self.press("ctrl+0", "ctrl+shift+r")
        self.review_notice("38-non-git-notice", "HEAD", "not in a git repository")

    def needs_you(self):
        win = self.window
        self.press("Escape", HIDE)
        start = len(self.wire.records())
        ask = rpc(self.host, "object.create", board=self.board, type="question",
                  frame=dict(x=2200, y=800, w=320, h=180),
                  props=dict(title="M6 question", question="Which M6 route should we take?", status="open",
                             asker=dict(name="M6 agent"),
                             options=[dict(id="left", label="Left"), dict(id="right", label="Right")]))["object"]

        def ready():
            requests = {(c, p["id"]) for c, k, p in self.wire.records()[start:]
                        if k == "request" and p["method"] == "board.get"}
            require(any(k == "reply" and (c, p["id"]) in requests and p["ok"]
                        and any(o["id"] == ask["id"] for o in p["result"]["objects"])
                        for c, k, p in self.wire.records()[start:]), "viewer has not loaded the off-canvas ask")

        until("question became available to the viewer", win.process, ready)
        before, start = self.snapshot(), len(self.wire.records())
        self.shot("34-hidden-before-needs-you", lambda im: self.chrome_pixels(im, True))

        def visited(image):
            state = drawer_state(win, image)
            require(state and state["selected"] == [0] and len(state["options"]) == 2,
                    f"hidden Ctrl+J did not land on the open question: {state}")
            return dict(self.chrome_pixels(image, True), drawer=state)

        self.shot("35-hidden-needs-you-landing", visited, lambda: self.press("ctrl+j"))
        self.receipt["hidden_needs_you_requests"] = self.no_writes(start, before)
        self.save()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "out"):
        parser.add_argument(f"--{flag}", required=True, type=Path)
    parser.set_defaults(scratch_parent=Path("/tmp"), terminal=False, terminal_regressions=False,
                        notes_only=False, changes_only=False, browser_only=False, html_video=False)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, journey, "M6 stacking, Git and Code tiles, and board chrome", {"ok": False, "frames": {}},
               "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
