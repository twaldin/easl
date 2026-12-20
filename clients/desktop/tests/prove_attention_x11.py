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
    COLORS, LiveWire, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, active_tab, bright_pixels, drawer_state,
    footer, frame, identical, interrupts, isolate, match, owned_terminal_board, record, require, rpc,
    scrimmed, software_display, switcher_state, tab_chips, terminal_glyphs, until,
    view_menu_rows, walkthrough_dock_top, walkthrough_stop_pixels,
)

BADGE_COLORS = {
    "blocked": COLORS["stale"],
    "question": (0x72, 0xd4, 0xf4),
    "marked": (0xf0, 0x80, 0xb4),
    "done": (0x62, 0xd1, 0x73),
}
OPTIONS = [dict(id="later", label="Later"), dict(id="now", label="Do it now")]


class AttentionWire(LiveWire):
    """Trace real host replies while each tab keeps its own live connection."""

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
                peer.relay(client, upstream)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except (OSError, ValueError, AssertionError, KeyError) as error:
            with self.lock:
                self.failure = error


def marker_identity(marker):
    return {key: marker[key] for key in ("id", "raisedAt")}


def dots(image, crop, color):
    left, top, _, _ = crop
    pixels = image.crop(crop)
    pending = {(left + i % pixels.width, top + i // pixels.width)
               for i, rgb in enumerate(pixels.getdata()) if rgb == color}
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
            return host_call("object.create", board=board, type=kind, overlap="allow",
                             frame=dict(zip("xywh", rect)), props=props)["object"]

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

        def tab_badge(image, index, color, *, present=True):
            tabs = list(tab_chips(window, image))
            require(len(tabs) == 2, f"expected two tab chips, got {tabs}")
            _, left, right = tabs[index]
            top = window.canvas_height + 8
            found = dots(image, (left, top, min(left + 13, right), top + 16), BADGE_COLORS[color])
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

        def landed(label, target, *, typing=True, original=None):
            def check(image):
                require(not scrimmed(window, image), "a dialog covers the board")
                dock = walkthrough_dock_top(image, window.canvas_height)
                w, h = (target["frame"][key] for key in "wh")
                rect = original or ((window.width - w) / 2, (dock - h) / 2, w, h)
                if typing is None:
                    try:
                        observed = walkthrough_stop_pixels(image, rect, dock, "ring")
                    except AssertionError:
                        observed = walkthrough_stop_pixels(image, rect, dock)
                else:
                    observed = walkthrough_stop_pixels(image, rect, dock, "ring" if typing else "selected")
                if target["type"] == "terminal":
                    x, y, w, h = rect
                    crop = tuple(map(round, (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)))
                    observed["pty_prompt_pixels"] = terminal_glyphs(image, crop, TERMINAL_PROMPT).histogram()[255]
                return dict(tile=target["id"], **tab(image, 0), **observed)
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

        def ask_landed(label, index, *, off_canvas=False):
            def check(image):
                require(not scrimmed(window, image), "a dialog covers the Needs-You drawer")
                state = drawer_state(window, image)
                require(state is not None and state["focused"] == 0 and len(state["rows"]) == 1,
                        f"the open ask does not have keyboard focus: {state}")
                require(state["selected"] == [0], f"the highlighted ask is not the tour stop: {state}")
                if off_canvas:
                    require(len(state["options"]) == 2, f"the off-canvas ask has no answer controls: {state}")
                return dict(**tab(image, index), drawer=state)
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
                x = window.width - 300 + 16
                require(all(not match(image.getpixel((x, y)), "focus") for y in range(40, window.canvas_height)),
                        "the answered row is still in the drawer")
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

        def view_menu(label):
            click(166, window.height - 10)

            def check(image):
                rows = view_menu_rows(window, image)
                require(len(rows) == 17, f"the View menu is missing commands: {rows}")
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
        host_call("object.update", id=origin["id"], props=dict(title="Origin shell"))
        origin["props"]["title"] = "Origin shell"

        review_root = box.scratch / "Review"
        review_root.mkdir()
        review = host_call("board.open", root=str(review_root))["board"]
        press("ctrl+shift+o")
        type_text("Review")

        def chooser(image):
            state = switcher_state(window, image)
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
            bounds = (0, 0, window.width, walkthrough_dock_top(image, window.canvas_height))
            badges = {name: dots(image, bounds, color) for name, color in BADGE_COLORS.items()}
            if {name: len(found) for name, found in badges.items()} != dict(blocked=2, question=1, marked=3, done=1):
                press("ctrl+9")
                raise AssertionError(f"expected the four severity badges on the overview: {badges}")
            return dict(**tab(image, 0), badges=badges, tab_dot=tab_badge(image, 0, "blocked"))
        shot("06-board-overview-all-attention-badges", overview)

        press("ctrl+p")
        type_text("Origin shell")
        shot("07-find-typing-origin", chooser)
        press("Return")
        original = landed("07b-origin-shell-ready", origin, typing=None)
        x, y, w, h = original
        click(x + w / 2, y + h / 2)
        landed("08-typing-origin", origin, original=original)
        pty_took(origin, "before-needs-you")
        press("ctrl+j")
        landed("09-j-from-typing-to-left-blocked", left)
        pty_took(left, "typed-on-left")
        press("ctrl+bracketleft")
        landed("10-back-restores-origin-and-typing", origin, original=original)
        pty_took(origin, "after-back-typing-origin")

        press("ctrl+j")
        landed("11-j-restarts-from-origin", left)
        press("ctrl+j")
        landed("12-j-visits-right-blocked-next", right)
        pty_took(right, "typed-on-right")
        for blocked in (left, right):
            lifecycle = tile(blocked["id"])["props"]["lifecycle"]
            require(lifecycle["state"] == "blocked" and not lifecycle.get("seen"), f"blocked became seen: {lifecycle}")
        press("ctrl+j")
        ask_landed("13-j-from-blocked-to-question", 0)
        answer(ask, primary)
        for blocked in (left, right):
            report(blocked, "working")
        shot("13b-answered-and-unblocked-tab-shows-marked", lambda image: dict(
             **tab(image, 0), primary_dot=tab_badge(image, 0, "marked")))

        start = len(wire.records())
        press("ctrl+j")
        landed("14-j-visits-first-marker-before-done", review_note, typing=False)
        ack(review_note["id"], "cleared", dict(marker=marker_identity(raised[review_note["id"]])), start)
        require(set(markers()) == {note["id"] for note in clear_notes}, "visiting one marker cleared other markers")
        rows = view_menu("15-view-menu-clear-attention-markers")
        start = len(wire.records())
        click(185, rows[-1])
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

        press("ctrl+j")
        ask_landed("18-j-crosses-to-background-off-canvas-question", 1, off_canvas=True)
        press("ctrl+bracketleft")
        landed("19-cross-tab-back-restores-finished-typing", done, original=done_rect)
        pty_took(done, "after-cross-tab-back")
        press("ctrl+j")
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
        window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "zmx", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    parser.set_defaults(scratch_parent=Path("/tmp"), terminal=False, terminal_regressions=False,
                        notes_only=False, changes_only=False, browser_only=False, html_video=False)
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
