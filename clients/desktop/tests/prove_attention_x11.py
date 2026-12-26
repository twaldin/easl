#!/usr/bin/env python3
"""Replay the Needs-You tour in private X11, against a real easld and zmx."""

import argparse
import os
import shlex
import signal
import socket
import threading
import time
from contextlib import ExitStack
from pathlib import Path

from prove_x11 import (
    BROWSER_DRAWER, COLORS, LiveWire, SIGNALS, THEME, TERMINAL_PROMPT, TILE_HEADER, Window, active_tab,
    bright_pixels, browser_drawer, browser_tile_pixels, browser_typing_shortcuts, canvas_outline, cpu_ms,
    drawer_left, drawer_state, footer, frame, go_to_state, identical, interrupts, isolate, match, owned_terminal_board, quiet, record,
    require, rpc, runs, scrimmed, setup_scope, software_display, switcher_state, tab_chips, terminal_glyphs, until,
    view_menu_rows, prompt_dock_top, walkthrough_stop_pixels,
)

BADGE_COLORS = {
    "blocked": COLORS["stale"],
    "question": THEME["ask"],
    "marked": THEME["marked"],
    "done": THEME["done"],
}
OPTIONS = [dict(id="later", label="Later"), dict(id="now", label="Do it now")]


class AttentionWire(LiveWire):
    """Trace real host replies while each tab keeps its own live connection."""

    def __init__(self, path, upstream):
        super().__init__(path, upstream)
        self.answer_on_read = None

    def answer_before_next_landing(self, board, ask):
        with self.lock:
            require(self.answer_on_read is None, "a landing race is already armed")
            self.answer_on_read = board, ask, max(link for link, _, _ in self.trace)

    def before_request(self, connection, request):
        with self.lock:
            if self.answer_on_read is None or request["method"] != "board.get":
                return
            board, ask, last_connection = self.answer_on_read
            if connection <= last_connection or request["params"].get("board") != board:
                return
            self.answer_on_read = None
        # The candidate's first read is still queued here; the real host answers it after committing the answer.
        rpc(self.upstream, "object.update", id=ask["id"], board=board, rev=ask["rev"],
            props=dict(status="answered", answer=dict(option="now")))
        with self.lock:
            self.trace.append((connection, "answered-before-read", dict(id=request["id"], ask=ask["id"])))

    def serve(self):
        workers = []
        try:
            while not self.stop.is_set():
                try:
                    client, _ = self.listener.accept()
                except socket.timeout:
                    continue
                connection = len(workers) + 1
                worker = threading.Thread(target=self.relay_tab, args=(client, connection))
                workers.append(worker)
                worker.start()
        finally:
            for worker in workers:
                worker.join()

    def relay_tab(self, client, connection):
        peer = LiveWire(self.path, self.upstream)
        peer.stop, peer.lock, peer.trace, peer.connection = self.stop, self.lock, self.trace, connection
        try:
            with client, socket.socket(socket.AF_UNIX) as upstream:
                client.settimeout(1)
                upstream.settimeout(1)
                upstream.connect(str(self.upstream))
                peer.relay(client, upstream, before_request=lambda request: self.before_request(connection, request))
        except (BrokenPipeError, ConnectionResetError):
            pass
        except (OSError, ValueError, AssertionError, KeyError) as error:
            with self.lock:
                self.failure = error


def marker_identity(marker):
    return {key: marker[key] for key in ("id", "raisedAt")}


def tinged(rgb, color):
    """Whether `rgb` is `color`, or a little darker under the shadow of the toolbar or the Prompt."""
    light = sum(rgb) / sum(color)
    return .8 <= light <= 1.02 and max(abs(a - b * light) for a, b in zip(rgb, color)) <= 3


def dots(image, crop, color):
    left, top, _, _ = crop
    pixels = image.crop(crop)
    pending = {(left + i % pixels.width, top + i // pixels.width)
               for i, rgb in enumerate(pixels.getdata()) if tinged(rgb, color)}
    found = []
    while pending:
        group, queue = [], [pending.pop()]
        for x, y in queue:
            group.append((x, y))
            for point in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)):
                if point in pending:
                    pending.remove(point)
                    queue.append(point)
        if len(group) >= 4:
            xs, ys = zip(*group)
            found.append([min(xs), min(ys), max(xs) + 1, max(ys) + 1])
    return sorted(found)


def one(boxes, what):
    require(len(boxes) == 1, f"expected one {what}: {boxes}")
    return boxes


# The part of the board that the toolbar and the pills beside it take.
TOOLBAR_ROW = 50


def callouts(boxes):
    """The bubbles and pills among `boxes` of one color, which are one line of text high."""
    return [box for box in boxes if 24 <= box[3] - box[1] <= 28 and box[2] - box[0] >= 60]


def journey(box, viewer, easld, receipt, save, *, zmx):
    detail = receipt["attention"]
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)

    with owned_terminal_board(box, easld, detail, save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, primary, namespace, _ = host
        input_log = box.scratch / "pty-input"
        input_log.touch()
        with (box.home / "terminal.rc").open("a", encoding="utf-8") as rc:
            rc.write('printf "%s\\n" "$PS1"\n'
                     'while IFS= read -r line; do printf "%s\\t%s\\n" "$EASL_TILE_ID" "$line" >> '
                     + shlex.quote(str(input_log)) + '; done\nexit\n')
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace))
        wire = AttentionWire(box.home / "viewer.sock", endpoint).start(box, stack)
        proc, log = stack.enter_context(box.child("attention-viewer", viewer, "--socket", wire.path,
                                                  "--no-recent", env=env))
        window = Window(box, display, proc)
        typed_lines = []

        def host_call(method, **params):
            return rpc(endpoint, method, **params)

        def snapshot(board=primary):
            return host_call("board.get", board=board)

        def tile(id, board=primary):
            return next(obj for obj in snapshot(board)["objects"] if obj["id"] == id)

        def create(kind, rect, *, board=primary, **props):
            props, scope = setup_scope(kind, props)
            return host_call("object.create", board=board, type=kind, overlap="allow",
                             frame=dict(zip("xywh", rect)), props=props, **scope)["object"]

        def report(tile, state, **extra):
            host_call("agent.report", tile=tile["id"], kind="fixture", state=state, **extra)

        def markers():
            return {entry["id"]: entry for entry in snapshot().get("attention", [])}

        def tab(image, index, count=2):
            tabs = list(tab_chips(window, image))
            require(len(tabs) == count, f"expected {count} tabs, got {tabs}")
            _, left, right = tabs[index]
            active = active_tab(window, image)
            require(active[0] == left, f"tab {index + 1} is not active: {tabs}")
            return dict(active_tab=index + 1, tab_bounds=[left, right])

        def tab_badge(image, index, color, *, present=True, count=2):
            tabs = list(tab_chips(window, image))
            require(len(tabs) == count, f"expected {count} tab chips, got {tabs}")
            _, left, right = tabs[index]
            top = window.canvas_height + 8
            found = dots(image, (left, top, right, top + 16), BADGE_COLORS[color])
            require(bool(found) == present, f"tab {index + 1} {color} dot: {found}")
            return found

        def press(*keys):
            window.xdo("key", "--delay", 25, *keys)

        def type_text(text):
            window.xdo("type", "--clearmodifiers", text)

        def click(x, y):
            window.xdo("mousemove", "--window", window.id, round(x), round(y), "click", 1)

        def shot(label, check):
            image = frame(window, receipt, label, check, time.monotonic())
            save()
            return image

        def landed(label, target, *, typing=True, original=None, count=2, flash=False):
            def check(image):
                require(not scrimmed(window, image), "a dialog covers the board")
                beside = drawer_left(window) if match(image.getpixel((window.width - 4, window.canvas_height - 4)), "panel") else None
                dock = prompt_dock_top(image, window.canvas_height, beside)
                w, h = (target["frame"][key] for key in "wh")
                # The panel stays open from the first question on, and a tile lands beside it.
                left = drawer_left(window)
                panel = all(match(image.getpixel((left + 3, y)), "panel") for y in range(0, window.canvas_height, 10))
                rect = original or (((left if panel else window.width) - w) / 2, (dock - h) / 2, w, h)
                if typing is None:
                    try:
                        observed = walkthrough_stop_pixels(image, rect, dock, "ring")
                    except AssertionError:
                        observed = walkthrough_stop_pixels(image, rect, dock)
                else:
                    color = "reveal" if flash else "ring" if typing else "selected"
                    observed = walkthrough_stop_pixels(image, rect, dock, color)
                if target["type"] == "terminal":
                    x, y, w, h = rect
                    crop = tuple(map(round, (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)))
                    observed["pty_prompt_pixels"] = terminal_glyphs(image, crop, TERMINAL_PROMPT).histogram()[255]
                if target["type"] == "browser":
                    observed.update(browser_tile_pixels(image, tuple(map(round, rect)), 1))
                if flash:
                    x, y, w, h = rect
                    edge = image.crop(tuple(map(round, (x - 5, y - 5, x + w + 5, y + h + 5))))
                    violet = sum(r >= 171 and abs(g - 90) <= 22 and b >= 222 for r, g, b in edge.getdata())
                    require(violet >= 30, "Go to Next Needs-You did not flash around the selected tile")
                    observed["reveal_pixels"] = violet
                return dict(tile=target["id"], **tab(image, 0, count=count), **observed)
            shot(label, check)
            return receipt["frames"][label]["stop_rect"]

        def pty_took(target, line):
            type_text(line)
            press("Return")
            typed_lines.append(f"{target['id']}\t{line}")

            def check():
                actual = input_log.read_text().splitlines()
                require(actual == typed_lines, f"PTY received {actual!r}, expected {typed_lines!r}")
            until(f"{target['props']['title']} received {line!r}", proc, check)
            detail["pty_input"] = typed_lines.copy()

        def ask_landed(label, index, *, off_canvas=False, count=2, others=0):
            """The one ask of tab `index` has the keys in the panel, above the `others` that other open tabs have."""
            def check(image):
                require(not scrimmed(window, image), "a dialog covers the Needs-You drawer")
                state = drawer_state(window, image)
                require(state is not None and state["focused"] == 0 and len(state["rows"]) == 1 + others,
                        f"the open ask does not have keyboard focus: {state}")
                if off_canvas:
                    require(len(state["options"]) == 2, f"the off-canvas ask has no answer controls: {state}")
                return dict(**tab(image, index, count=count), drawer=state)
            shot(label, check)

        def answer(target, board):
            press("2", "ctrl+j", "Return")

            def check():
                props = tile(target["id"], board)["props"]
                require(props["status"] == "answered" and props.get("answer", {}).get("option") == "now",
                        f"keyboard did not send option 2 to {target['id']}: {props}")
                return props["answer"]
            detail.setdefault("answers", {})[target["id"]] = until("host recorded keyboard answer", proc, check)

            def reflected():
                image = window.capture()
                x = drawer_left(window) + 12
                column = [image.getpixel((x, y)) for y in range(window.canvas_height)]
                # Only an open question is that high.
                require(not runs(column, lambda rgb: match(rgb, "body"), 60), "the answered question is still in the drawer")
            until("viewer reflected the host answer", proc, reflected)

        def ack(target, field, guard, start):
            def check():
                rows = wire.records()[start:]
                wanted = [(link, msg) for link, kind, msg in rows if kind == "request"
                          and msg["method"] == "view.seen" and msg["params"]["id"] == target]
                for link, request in wanted:
                    if not all(request["params"].get(key) == value for key, value in guard.items()):
                        continue
                    for at, kind, reply in rows:
                        if at == link and kind == "reply" and reply["id"] == request["id"] and (
                            reply.get("ok") and reply["result"].get(field) is True
                        ):
                            return dict(params=request["params"], result=reply["result"])
                raise AssertionError(f"no accepted view.seen for {target}, with {guard}: {wanted}")
            detail.setdefault("seen", {})[target] = until("host accepted guarded view.seen", proc, check)

        def view_menu(label, *, at_bottom=False):
            click(166, window.height - 10)
            if at_bottom:
                until("View menu opened", proc, lambda: view_menu_rows(window, window.capture()))
                window.xdo("mousemove", "--window", window.id, 185, window.canvas_height - 20,
                           "click", "--repeat", 8, 5)
                quiet(proc)

            def check(image):
                rows = view_menu_rows(window, image)
                require(len(rows) >= 7, f"the View menu shows too few commands: {rows}")
                return dict(rows=rows)
            shot(label, check)
            return receipt["frames"][label]["rows"]

        until("initial board load", proc, lambda: require(f"board.get loaded board={primary} " in log.read_text(),
                                                          "primary board not loaded"))
        shot("01-primary-empty", lambda image: dict(**footer(window, image), **tab(image, 0, count=1)))
        press("ctrl+t")

        def created_origin():
            objects = snapshot()["objects"]
            require(len(objects) == 1 and objects[0]["type"] == "terminal", "New Terminal did not create the origin")
            return objects[0]
        origin = until("origin terminal created", proc, created_origin)
        # A new terminal is higher than the space above the Prompt in this small window.
        origin = host_call("object.update", id=origin["id"], frame=dict(w=600, h=360), props=dict(title="Origin shell"))["object"]

        review_root = box.scratch / "Review"
        review_root.mkdir()
        review = host_call("board.open", root=str(review_root))["board"]
        press("ctrl+shift+o")
        type_text("Review")

        def chooser(image, state_of=switcher_state):
            state = state_of(window, image)
            require(state and len(state["rows"]) == 1 and state["focused"] == 0, f"expected one focused match: {state}")
            return state
        shot("02-open-review-tab", chooser)
        press("Return")
        shot("03-review-tab-before-event", lambda image: tab(image, 1))
        press("ctrl+1")
        shot("04-primary-tab-before-event", lambda image: dict(**tab(image, 0),
             review_dots=tab_badge(image, 1, "question", present=False)))
        off_canvas = create("question", (0, 0, 380, 244), board=review, question="Approve the extra review?",
                            options=OPTIONS, asker=dict(name="Review agent"), keep=True)
        host_call("object.update", id=off_canvas["id"], frame=dict(w=0))
        require(tile(off_canvas["id"], review)["frame"]["w"] == 0, "the review ask still has a drawable frame")
        shot("05-background-question-updates-inactive-tab", lambda image: dict(**tab(image, 0),
             review_dots=tab_badge(image, 1, "question")))

        ask = create("question", (1200, -680, 380, 244), question="Ship the desktop parity change?",
                     options=OPTIONS, asker=dict(name="Desktop agent"), keep=True)
        right = create("terminal", (2200, 100, 360, 210), title="Blocked right")
        left = create("terminal", (1250, 100, 420, 230), title="Blocked left")
        review_note = create("note", (1280, 810, 310, 160), title="Marked review note")
        clear_notes = [create("note", (x, y, 245, 125), title=title) for x, y, title in (
            (2200, 880, "Unvisited marker one"), (2520, 890, "Unvisited marker two"),
        )]
        done = create("terminal", (3100, 420, 370, 190), title="Finished unseen")
        report(right, "blocked", message="Approve the right task")
        report(left, "blocked", message="Approve the left task")
        for note in (review_note, *clear_notes):
            host_call("view.attention", id=note["id"], message=f"Review {note['props']['title']}")
        raised = markers()
        require(set(raised) == {note["id"] for note in (review_note, *clear_notes)}, f"wrong markers: {raised}")
        report(done, "working")
        report(done, "idle", final="The review is ready")
        unseen = tile(done["id"])
        click(945, 35)
        require(unseen["props"]["lifecycle"]["state"] == "done", "the done fixture was not unseen")
        press("ctrl+9")

        def overview(image):
            bounds = (0, 0, window.width, prompt_dock_top(image, window.canvas_height))
            # The ring of a tile that is only done is quiet: at 0xa8 of its color.
            done = tuple(round(a + (b - a) * 0xa8 / 255) for a, b in zip(COLORS["background"], BADGE_COLORS["done"]))
            found = {name: dots(image, bounds, color) for name, color in dict(BADGE_COLORS, done=done).items()}
            asks = callouts(found["blocked"])
            rings = {name: [box for box in boxes if box[2] - box[0] >= 30 and box not in callouts(boxes)]
                     for name, boxes in found.items()}
            if {name: len(boxes) for name, boxes in rings.items()} != dict(blocked=2, question=1, marked=3, done=1):
                press("ctrl+9")
                raise AssertionError(f"expected a ring round each tile that needs the user: {rings}")
            require(len(asks) == 2, f"expected a bubble for each blocked terminal: {asks}")
            for bubble, ring in zip(asks, rings["blocked"]):
                away = max(ring[0] - bubble[2], bubble[0] - ring[2], ring[1] - bubble[3], bubble[1] - ring[3])
                require(away <= 6, f"the bubble {bubble} is not at its terminal {ring}")
            return dict(**tab(image, 0), rings=rings, bubbles=asks, tab_dot=tab_badge(image, 0, "blocked"))
        shot("06-board-overview-rings-and-bubbles", overview)

        def bubble_of(image, target):
            """The bubble of the one blocked terminal in view; none while it has the keys. The pills are beside the toolbar."""
            found = dots(image, (0, 0, window.width, prompt_dock_top(image, window.canvas_height)), BADGE_COLORS["blocked"])
            w = target["frame"]["w"]
            require(any(abs(box[2] - box[0] - w) <= 14 for box in found), f"no ring round {target['id']}: {found}")
            return [box for box in callouts(found) if box[1] >= TOOLBAR_ROW]

        def press_callout(box):
            click((box[0] + box[2]) / 2, (box[1] + box[3]) / 2)

        press_callout(receipt["frames"]["06-board-overview-rings-and-bubbles"]["bubbles"][0])
        landed("06b-bubble-gives-its-terminal-the-keys", left)
        pty_took(left, "answered-from-the-bubble")
        require(not bubble_of(window.capture(), left), "the bubble covers a terminal that has the keys")
        press("ctrl+Escape")
        shot("06c-bubble-at-100", lambda image: dict(bubbles=one(bubble_of(image, left), "bubble at the terminal")))

        def pills(image):
            below = dots(image, (0, TOOLBAR_ROW, window.width, prompt_dock_top(image, window.canvas_height)), BADGE_COLORS["blocked"])
            require(not below, f"a blocked terminal is still in view: {below}")
            asks = callouts(dots(image, (0, 0, window.width, TOOLBAR_ROW), BADGE_COLORS["blocked"]))
            require(len(asks) == 2, f"expected a pill for each blocked terminal beside the toolbar: {asks}")
            return dict(pills=asks)
        window.xdo("mousemove", "--window", window.id, window.width // 2, 300, "click", "--repeat", 12, 5)
        shot("06d-pills-point-to-blocked-terminals", pills)
        press_callout(receipt["frames"]["06d-pills-point-to-blocked-terminals"]["pills"][0])
        landed("06e-pill-gives-its-terminal-the-keys", left)
        pty_took(left, "answered-from-the-edge")

        press("ctrl+Escape")
        click(window.width // 2, 300)
        image = window.capture()
        top = prompt_dock_top(image, window.canvas_height)
        row = one([box for box in dots(image, (100, top, window.width // 2, top + 34), BADGE_COLORS["blocked"])
                   if box[2] - box[0] >= 6 and box[3] - box[1] >= 6][:1], "mark of the agent that waits in the Prompt")
        window.xdo("mousemove", "--window", window.id, window.width // 2, 300, "click", "--repeat", 12, 5)
        quiet(proc)
        middle = (row[0][1] + row[0][3]) // 2
        # Go to is the last of its buttons.
        *_, (start, end) = runs([image.getpixel((x, middle - 7)) for x in range(row[0][2], window.width // 2 + 318)],
                              lambda rgb: match(rgb, "raised"), 24)
        click(row[0][2] + (start + end) / 2, middle)
        landed("06f-prompt-goes-to-the-agent-that-waits", left)
        pty_took(left, "answered-from-the-prompt")

        report(left, "working")
        press("ctrl+Escape", "Escape", "ctrl+9")
        quiet(proc)
        time.sleep(1)
        spent = cpu_ms(proc.pid)
        time.sleep(10)
        detail["idle_cpu_ms_in_10_s"] = spent = cpu_ms(proc.pid) - spent
        require(spent <= 100, f"a board with a working, a blocked and a finished agent used {spent} ms in 10 s at rest")
        report(left, "blocked", message="Approve the left task")
        shot("06g-board-overview-again", overview)

        press("ctrl+p")
        type_text("Origin shell")
        shot("07-find-typing-origin", lambda image: chooser(image, go_to_state))
        press("Return")
        original = landed("07b-origin-shell-ready", origin, typing=None)
        x, y, w, h = original
        click(x + w / 2, y + h / 2)
        landed("08-typing-origin", origin, original=original)
        pty_took(origin, "before-needs-you")
        press("ctrl+alt+y")
        def hidden(image):
            require(not list(tab_chips(window, image)) and match(image.getpixel((4, window.height - 4)), "background"),
                    "terminal chrome shortcut did not hide the footer")
            return dict(chrome_hidden=True)
        shot("08b-chrome-hidden-while-typing", hidden)
        pty_took(origin, "typed-with-chrome-hidden")
        press("ctrl+alt+y")
        landed("08c-chrome-restored-while-typing", origin, original=original)
        # A typing terminal keeps Ctrl+J and Ctrl+[; Shift gives them to the board.
        press("ctrl+shift+j")
        landed("09-j-from-typing-to-left-blocked", left)
        pty_took(left, "typed-on-left")
        press("ctrl+shift+bracketleft")
        landed("10-back-restores-origin-and-typing", origin, original=original)
        pty_took(origin, "after-back-typing-origin")

        press("ctrl+shift+j")
        landed("11-j-restarts-from-origin", left)
        press("ctrl+shift+j")
        landed("12-j-visits-right-blocked-next", right)
        pty_took(right, "typed-on-right")
        for blocked in (left, right):
            lifecycle = tile(blocked["id"])["props"]["lifecycle"]
            require(lifecycle["state"] == "blocked" and not lifecycle.get("seen"), f"blocked became seen: {lifecycle}")
        press("ctrl+shift+j")
        ask_landed("13-j-from-blocked-to-question", 0, others=1)
        answer(ask, primary)
        for blocked in (left, right):
            report(blocked, "working")
        shot("13b-answered-and-unblocked-tab-shows-marked", lambda image: dict(
             **tab(image, 0), primary_dot=tab_badge(image, 0, "marked")))

        start = len(wire.records())
        press("ctrl+j")
        landed("14-j-visits-first-marker-before-done", review_note, typing=False, flash=True)
        ack(review_note["id"], "cleared", dict(marker=marker_identity(raised[review_note["id"]])), start)
        require(set(markers()) == {note["id"] for note in clear_notes}, "visiting one marker cleared other markers")
        rows = view_menu("15-view-menu-clear-attention-markers", at_bottom=True)
        start = len(wire.records())
        click(185, rows[-3])
        for note in clear_notes:
            ack(note["id"], "cleared", dict(marker=marker_identity(raised[note["id"]])), start)
        require(not markers(), "View menu did not clear every marker on the primary board")
        require(tile(done["id"])["props"]["lifecycle"]["state"] == "done", "clear markers also saw the done terminal")
        shot("15b-cleared-tab-shows-done", lambda image: dict(
             **tab(image, 0), primary_dot=tab_badge(image, 0, "done")))

        rows = view_menu("16-view-menu-go-to-next-needs-you")
        start = len(wire.records())
        click(185, rows[1])
        done_rect = landed("17-menu-goes-to-done-terminal", done)
        ack(done["id"], "seen", dict(rev=unseen["rev"]), start)
        lifecycle = tile(done["id"])["props"]["lifecycle"]
        require(lifecycle["state"] == "idle" and lifecycle.get("seen") is True, f"done was not persisted seen: {lifecycle}")
        pty_took(done, "typed-on-finished")

        press("ctrl+shift+j")
        ask_landed("18-j-crosses-to-background-off-canvas-question", 1, off_canvas=True)
        press("ctrl+bracketleft")
        landed("19-cross-tab-back-restores-finished-typing", done, original=done_rect)
        pty_took(done, "after-cross-tab-back")
        press("ctrl+shift+j")
        ask_landed("20-j-revisits-off-canvas-question", 1, off_canvas=True)
        answer(off_canvas, review)

        report(left, "blocked", message="Another approval on the background board")
        shot("21-background-blocked-update-keeps-review-in-front", lambda image: dict(**tab(image, 1),
             primary_dot=tab_badge(image, 0, "blocked")))
        press("ctrl+j")
        landed("22-j-wraps-from-last-tab-to-newly-blocked", left)
        pty_took(left, "typed-after-wrap")
        report(left, "working")
        press("ctrl+Escape")
        quiet_footer = (285, window.height - 20, 680, window.height)
        before = shot("23-no-tab-needs-you", lambda image: dict(**tab(image, 0),
                      primary_dot=tab_badge(image, 0, "blocked", present=False),
                      review_dot=tab_badge(image, 1, "question", present=False))).crop(quiet_footer)
        press("ctrl+j")

        def nothing_needs_you(image):
            require(not identical(image.crop(quiet_footer), before) and bright_pixels(image, quiet_footer) >= 10,
                    "there is no empty tour notice")
            require(not scrimmed(window, image), "the empty tour opened a dialog")
            return dict(**tab(image, 0), notice_ink=bright_pixels(image, quiet_footer))
        shot("24-nothing-needs-you", nothing_needs_you)

        history_root = box.scratch / "History"
        history_root.mkdir()
        history = host_call("board.open", root=str(history_root))["board"]
        press("ctrl+shift+o")
        type_text("History")
        shot("25-open-third-tab", chooser)
        press("Return")
        shot("26-third-tab-open", lambda image: tab(image, 2, count=3))
        press("ctrl+1")
        shot("27-browser-board-active", lambda image: tab(image, 0, count=3))

        browser = create("browser", (4200, 100, 480, 260), title="History browser",
                         url="https://example.test/history", drawingMachine=BROWSER_DRAWER)
        seen, _ = stack.enter_context(browser_drawer(endpoint, primary, (browser["id"],)))
        back, forward = "ctrl+bracketleft", "ctrl+bracketright"
        browser_proof = detail["browser_input"] = {}

        def typing(stream):
            return [event for params, _ in seen("surface.input", stream) for event in params["events"]
                    if event["kind"] in ("text", "key", "compose", "unmark")]

        def page_takes(label, key, *, previous=None):
            streams = [link for _, link in seen("surface.stream")]
            require(streams and streams[-1] != previous, f"{label}: did not get a fresh picture stream: {streams}")
            stream = streams[-1]
            before = len(typing(stream))
            press(key)

            def check():
                events = typing(stream)[before:]
                chars = [e.get("text") or e.get("chars") or e.get("plain") for e in events
                         if e["kind"] == "text" or (e["kind"] == "key" and e["action"] == "down")]
                require(chars == [key], f"{label}: browser did not type {key!r}: {events}")
                return dict(stream=stream, chars=chars)

            browser_proof[label] = until(label, proc, check)
            save()
            return stream

        def new_ask(board, text):
            return create("question", (20, 30, 380, 244), board=board, question=text, options=OPTIONS,
                          asker=dict(name="History agent"), keep=True)

        def active_ask_badge(image, index):
            return dict(**tab(image, 0, count=3), question_dot=tab_badge(image, index, "question", count=3))

        press("ctrl+p")
        type_text("History browser")
        shot("28-go-to-browser", lambda image: chooser(image, go_to_state))
        press("Return")
        browser_rect = landed("29-browser-stream-ready", browser, typing=None, count=3)
        click(40, 100)

        def unselected_browser(image, around=4):
            require(canvas_outline(image, window.width, window.canvas_height) is None, "the browser is still selected")
            return dict(**tab(image, 0, count=3), **browser_tile_pixels(image, tuple(map(round, browser_rect)), 1, around))

        shot("30-live-browser-before-marker", unselected_browser)
        host_call("view.attention", id=browser["id"], message="Review the live browser")
        shot("31-marked-ready-browser", lambda image: dict(
             **unselected_browser(image, 8), dot=tab_badge(image, 0, "marked", count=3)))
        press("ctrl+j")
        landed("32-tour-focuses-ready-browser", browser, count=3)
        stream = page_takes("tour to streaming browser", "y")
        browser_proof["editing_chords"] = browser_typing_shortcuts(window, lambda: typing(stream))
        press(back)
        shot("33-back-from-typing-browser-restores-no-selection", unselected_browser)
        press(forward)
        browser_rect = landed("34-forward-refocuses-browser", browser, count=3)

        stale = new_ask(history, "Answered before the tour can land")
        before = shot("34a-stale-target-appears-in-background-tab",
                      lambda image: active_ask_badge(image, 2)).crop(quiet_footer)
        wire.answer_before_next_landing(history, stale)
        press("ctrl+j")

        def stale_read():
            records = wire.records()
            for link, kind, action in records:
                if kind != "answered-before-read":
                    continue
                for at, reply_kind, reply in records:
                    if at == link and reply_kind == "reply" and reply["id"] == action["id"]:
                        require(reply.get("ok"), f"the candidate did not receive a live snapshot: {reply}")
                        scene = reply["result"]
                        require(scene["board"] == history, "the landing read was for the wrong board")
                        props = next(obj["props"] for obj in scene["objects"] if obj["id"] == stale["id"])
                        require(props["status"] == "answered", f"foreground snapshot still had an open ask: {props}")
                        return dict(board=history, ask=stale["id"], connection=link, status=props["status"])
            raise AssertionError("no candidate snapshot after answering the background ask")

        detail["stale_landing"] = until("foreground read after the racing answer", proc, stale_read)

        def stale_declined(image):
            require(not identical(image.crop(quiet_footer), before) and bright_pixels(image, quiet_footer) >= 10,
                    "the stale tour did not show a notice")
            return dict(**tab(image, 0, count=3), question_dot=tab_badge(image, 2, "question", present=False, count=3))

        shot("34b-stale-visit-keeps-origin-tab", stale_declined)
        landed("34c-stale-visit-keeps-origin-typing", browser, original=browser_rect, count=3)
        require(page_takes("typing after declined stale visit", "g") == stream, "stale landing replaced origin stream")
        press(back)
        shot("34d-stale-visit-did-not-add-a-history-stop", unselected_browser)
        press(forward)
        browser_rect = landed("34e-forward-still-restores-browser", browser, count=3)

        middle = new_ask(review, "This middle stop will close")
        shot("35-middle-tab-needs-you", lambda image: active_ask_badge(image, 1))
        press("ctrl+j")
        ask_landed("36-tour-from-browser-to-middle-tab", 1, count=3)
        press(back)
        landed("37-cross-tab-back-restores-browser-typing", browser, original=browser_rect, count=3)
        stream = page_takes("typing after cross-tab Back", "u", previous=stream)
        press(forward)
        ask_landed("38-forward-from-typing-browser-to-middle-tab", 1, count=3)
        press(back)
        landed("39-back-from-middle-tab-again", browser, original=browser_rect, count=3)
        stream = page_takes("typing after second cross-tab Back", "i", previous=stream)

        new_ask(history, "This last stop stays open")
        shot("40-last-tab-needs-you", lambda image: active_ask_badge(image, 2))
        press("ctrl+j")
        ask_landed("41-visit-middle-of-three-tabs", 1, count=3, others=1)
        press("ctrl+j")
        ask_landed("42-visit-last-of-three-tabs", 2, count=3, others=1)
        _, _, right = list(tab_chips(window, window.capture()))[1]
        # The x is there once the pointer is.
        window.xdo("mousemove", "--window", window.id, right - 12, window.canvas_height + 16)
        quiet(proc)
        click(right - 12, window.canvas_height + 16)
        window.xdo("mousemove", "--window", window.id, 40, 100)
        ask_landed("43-close-middle-tab-without-leaving-last", 1)
        require(tile(middle["id"], review)["props"]["status"] == "open", "closing the tab changed its host ask")
        press(back)
        landed("44-back-skips-closed-tab-and-restores-browser", browser, original=browser_rect)
        page_takes("typing after skipping closed tab", "o", previous=stream)
        press(forward)
        ask_landed("45-forward-skips-closed-tab-to-last", 1)

        leaked = [event for event in typing(None)
                  if event["kind"] == "key" and event.get("plain") in ("[", "]", "bracketleft", "bracketright")]
        require(not leaked, f"history shortcuts leaked to the typing browser: {leaked}")
        browser_proof["history_keys_delivered_to_page"] = leaked
        save()
        press("Escape")
        window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "zmx", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    parser.set_defaults(scratch_parent=Path("/tmp"), terminal=False, terminal_regressions=False,
                        notes_only=False, changes_only=False, browser_only=False)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "zmx", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *proof: journey(*proof, zmx=args.zmx.resolve(strict=True)),
               "Needs-You, live tab updates, keyboard handoff, and host acknowledgments",
               {"ok": False, "frames": {}, "attention": {}}, "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
