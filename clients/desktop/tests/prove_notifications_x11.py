#!/usr/bin/env python3
"""Prove native agent notices on private X11 and D-Bus with a real viewer and easld."""

import argparse
from contextlib import ExitStack, contextmanager
import ctypes as c
import json
import os
from pathlib import Path
import signal
import sys
import threading
import time

sys.dont_write_bytecode = True

SERVICE = "org.freedesktop.Notifications"
OBJECT = "/org/freedesktop/Notifications"
SCREEN = (1280, 880)


def notification_service(log, ready):
    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib

    # The fixture also handles the single EWMH message GPUI uses to activate a window.
    xlib = c.CDLL("libX11.so.6")
    ptr, xid, integer, string = c.c_void_p, c.c_ulong, c.c_int, c.c_char_p

    def bind(name, result, *args):
        fn = getattr(xlib, "X" + name)
        fn.restype, fn.argtypes = result, args
        return fn

    display = bind("OpenDisplay", ptr, string)(None)
    root = bind("DefaultRootWindow", xid, ptr)(display)
    atom = bind("InternAtom", xid, ptr, string, integer)(display, b"_NET_ACTIVE_WINDOW", 0)
    select = bind("SelectInput", integer, ptr, xid, c.c_long)
    select(display, root, 1 << 19)  # SubstructureNotify
    create = bind("CreateSimpleWindow", xid, ptr, xid, integer, integer, c.c_uint, c.c_uint, c.c_uint, xid, xid)
    map_window = bind("MapRaised", integer, ptr, xid)
    unmap = bind("UnmapWindow", integer, ptr, xid)
    raise_window = bind("RaiseWindow", integer, ptr, xid)
    focus = bind("SetInputFocus", integer, ptr, xid, integer, xid)
    flush = bind("Flush", integer, ptr)
    clear = bind("ClearWindow", integer, ptr, xid)
    color = bind("SetForeground", integer, ptr, ptr, xid)
    text = bind("DrawString", integer, ptr, xid, ptr, integer, integer, string, integer)
    gc = bind("CreateGC", ptr, ptr, xid, xid, ptr)(display, root, 0, None)

    class Font(c.Structure):
        _fields_ = [("ext_data", ptr), ("id", xid)]

    font = bind("LoadQueryFont", c.POINTER(Font), ptr, string)(display, b"7x13")
    if font:
        bind("SetFont", integer, ptr, ptr, xid)(display, gc, font.contents.id)

    pending = bind("Pending", integer, ptr)
    next_event = bind("NextEvent", integer, ptr, ptr)
    toast = create(display, root, 866, 134, 370, 94, 1, 0x555a62, 0x202226)
    aside = create(display, root, 1038, 30, 198, 46, 1, 0x555a62, 0x202226)
    select(display, toast, (1 << 15) | (1 << 2))  # Expose, ButtonPress
    select(display, aside, 1 << 15)
    map_window(display, aside)
    flush(display)

    class Event(c.Structure):
        _fields_ = [("kind", integer), ("serial", xid), ("sent", integer), ("display", ptr),
                    ("window", xid), ("message_type", xid)]

    def draw(window, lines):
        clear(display, window)
        for top, line, ink in lines:
            data = line.encode("ascii", errors="replace")
            color(display, gc, ink)
            text(display, window, gc, 15, top, data, len(data))
        flush(display)

    def record_call(**row):
        with log.open("a") as stream:
            stream.write(json.dumps(row) + "\n")

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()

    class Notifications(dbus.service.Object):
        id = 50
        cards = {}

        def refresh(self):
            if not self.cards:
                unmap(display, toast)
                flush(display)
                return
            map_window(display, toast)
            self.draw_card()

        def draw_card(self):
            if self.cards:
                title, body = next(reversed(self.cards.values()))
                folder, _, message = body.partition("\n")
                draw(toast, [(22, "easl  /  " + folder, 0xaeb6c2),
                             (49, title, 0xffffff), (74, message, 0xe6e8ec)])

        @dbus.service.method(SERVICE, in_signature="susssasa{sv}i", out_signature="u")
        def Notify(self, app, replaces, icon, title, body, actions, hints, timeout):
            id = int(replaces)
            if not id:
                self.id += 1
                id = self.id
            self.cards[id] = (str(title), str(body))
            self.refresh()
            record_call(method="Notify", app=app, id=id, replaces=replaces, title=title,
                        body=body, actions=list(actions), window=toast)
            return id

        @dbus.service.method(SERVICE, in_signature="u")
        def CloseNotification(self, id):
            record_call(method="CloseNotification", id=id, existed=id in self.cards)
            if self.cards.pop(id, None) is not None:
                self.refresh()
                self.NotificationClosed(id, 3)

        @dbus.service.signal(SERVICE, signature="us")
        def ActionInvoked(self, id, action):
            record_call(method="ActionInvoked", id=id, action=action)

        @dbus.service.signal(SERVICE, signature="uu")
        def NotificationClosed(self, id, reason):
            pass

    daemon = Notifications(dbus.service.BusName(SERVICE, bus=bus, do_not_queue=True), OBJECT)

    def handle_events(*_):
        raw = (c.c_long * 24)()
        while pending(display):
            next_event(display, raw)
            event = Event.from_buffer(raw)
            if event.kind == 33 and event.message_type == atom:
                raise_window(display, event.window)
                focus(display, event.window, 2, 0)
                flush(display)
            elif event.kind == 12 and event.window == aside:
                draw(aside, [(27, "Other application", 0xe6e8ec)])
            elif event.kind == 12 and event.window == toast:
                daemon.draw_card()
            elif event.kind == 4 and event.window == toast and daemon.cards:
                daemon.ActionInvoked(next(reversed(daemon.cards)), "default")
        return True

    handle_events()
    GLib.io_add_watch(bind("ConnectionNumber", integer, ptr)(display), GLib.PRIORITY_DEFAULT,
                     GLib.IO_IN, handle_events)
    # Xlib also reads events while it sends, as a card goes, and the watch does not tell of those.
    GLib.timeout_add(50, handle_events)
    ready.write_text(str(aside))
    GLib.MainLoop().run()


if len(sys.argv) > 1 and sys.argv[1] == "--serve":
    notification_service(*map(Path, sys.argv[2:]))
    sys.exit()

from prove_attention_x11 import AttentionWire, BADGE_COLORS, dots
from prove_x11 import (
    SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, active_tab, config_dir, frame, interrupts, isolate, owned_terminal_board,
    prompt_dock_top, record, require, rpc, setup_scope, sha256, software_display,
    switcher_state, tab_chips, terminal_glyphs, until, walkthrough_stop_pixels,
)


class ReadGate(AttentionWire):
    def __init__(self, path, upstream):
        super().__init__(path, upstream)
        self.reads = threading.Event()

    def relay_tab(self, client, connection):
        if connection == 1:
            with self.lock:
                self.client = client
        super().relay_tab(client, connection)

    def before_request(self, connection, request):
        if request["method"] == "board.get":
            require(self.reads.wait(5), "proof did not release the private snapshot")


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in
                              (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, primary, namespace, _ = host
        display, env = software_display(box, stack, screen=SCREEN)
        address = f"unix:path={box.scratch / 'bus'}"
        config_dir(box.home / "desktop-config")
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   DBUS_SESSION_BUS_ADDRESS=address, EASL_DESKTOP_CONFIG_DIR=str(box.home / "desktop-config"))
        if "LD_LIBRARY_PATH" in os.environ:
            env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
        bus, _ = stack.enter_context(box.child("notification-bus", "dbus-daemon", "--session", "--nofork", "--nopidfile", f"--address={address}"))
        until("private bus", bus, lambda: require((box.scratch / "bus").is_socket(), "bus not ready"))
        log, ready = box.scratch / "notifications.jsonl", box.scratch / "other-window"
        log.touch()
        service, _ = stack.enter_context(box.child("notification-service", "/usr/bin/python3", Path(__file__).resolve(),
                                                   "--serve", log, ready, env=env))
        def other_window():
            require(ready.exists() and ready.stat().st_size, "notification service not ready")
            return int(ready.read_text())

        aside = until("private notification service", service, other_window)
        wire = ReadGate(box.home / "viewer.sock", endpoint).start(box, stack)
        stack.callback(wire.reads.set)
        background_root = box.scratch / "Release"
        background_root.mkdir()
        background = rpc(endpoint, "board.open", root=str(background_root))["board"]

        def create(board, rect, title, *, name=None):
            props, scope = setup_scope("terminal", dict(title=title, **({"name": name} if name else {})))
            return rpc(endpoint, "object.create", board=board, type="terminal", overlap="allow",
                       frame=dict(zip("xywh", rect)), props=props, **scope)["object"]

        local = create(primary, (0, 0, 490, 250), "Local shell", name="Cedar")
        remote = create(background, (810, -310, 480, 250), "Release shell", name="Juniper")
        remote_other = create(background, (0, 0, 290, 150), "Release notes")

        def agent(tile, state, **extras):
            rpc(endpoint, "agent.report", tile=tile["id"], kind="fixture", state=state, **extras)

        def object_now(board, tile):
            return next(obj for obj in rpc(endpoint, "board.get", board=board)["objects"] if obj["id"] == tile["id"])

        def rows():
            return [json.loads(line) for line in log.read_text().splitlines()]

        def take(index, method, **want):
            calls = rows()
            require(len(calls) > index, f"expected {method} after {index} calls; got {calls}")
            row = calls[index]
            require(row["method"] == method and all(row.get(key) == value for key, value in want.items()),
                    f"expected {method} {want!r}; got {row!r}")
            return row

        def shot_desktop(label):
            geometry = "x".join(map(str, SCREEN))
            box.run("ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "x11grab", "-draw_mouse", "0",
                    "-video_size", geometry, "-i", display["DISPLAY"], "-frames:v", "1", "-threads", "1",
                    box.out / f"{label}.png", env=display, check=True)

        @contextmanager
        def launch(name, **extra):
            with box.child(name, viewer, "--socket", wire.path, "--board", primary, "--no-recent",
                           env=dict(env, **extra)) as (proc, viewer_log):
                yield Window(box, display, proc), proc, viewer_log

        def focus(window, target):
            window.xdo("windowfocus", "--sync", target)
            require(int(window.xdo("getwindowfocus")) == int(target), "X11 focus did not change")
            time.sleep(.15)

        def test_tab(window, image, index, count=2):
            tabs = list(tab_chips(window, image))
            require(len(tabs) == count and active_tab(window, image)[0] == tabs[index][1], f"wrong active tab: {tabs}")
            return dict(active_tab=index + 1)

        agent(local, "blocked", message="Already waiting before launch")
        with launch("notice-viewer") as (window, proc, viewer_log):
            def loaded(board=primary, start=0):
                until(f"viewer sampled {board}", proc, lambda: require(
                    f"board.get loaded board={board} " in viewer_log.read_text()[start:], "snapshot not loaded"))
                time.sleep(.15)

            def change(tile, state, *, board=primary, **extras):
                start = len(viewer_log.read_text())
                agent(tile, state, **extras)
                loaded(board, start)

            def post(index, title, body, replaces=0):
                return until(title, proc, lambda: take(index, "Notify", app="easl", title=title, body=body,
                                                       replaces=replaces, actions=["default", "Open"]))

            focus(window, aside)
            wire.reads.set()
            loaded()
            require(not rows(), "notified about a tile already blocked at open")

            # A state that only changed across a disconnect is another baseline, not an announcement.
            wire.reads.clear()
            wire.disconnect()
            agent(local, "blocked", message="Changed while disconnected")
            start = len(viewer_log.read_text())
            wire.reads.set()
            loaded(start=start)
            require(not rows(), "announced an unseen lifecycle transition across a break")

            focus(window, window.id)
            change(local, "blocked", message="Changed with easl focused")
            require(not rows(), "notified while easl was focused")
            change(local, "working")
            focus(window, aside)
            change(local, "idle")
            folder = box.cwd.name
            done = post(0, "Cedar is done", f"{folder}\nFinished and waiting for your next prompt.")
            until("done badge painted", proc, lambda: require(
                dots(window.capture(), (0, window.canvas_height + 5, 140, window.canvas_height + 27),
                     BADGE_COLORS["done"]), "board has not painted the done state"))
            shot_desktop("done")
            snapshot = object_now(primary, local)
            require(snapshot["props"]["lifecycle"]["state"] == "done", "fixture did not finish")
            require(rpc(endpoint, "view.seen", board=primary, id=local["id"], rev=snapshot["rev"])["seen"],
                    "host did not acknowledge done")
            until("seen withdraws old notification", proc, lambda: take(1, "CloseNotification", id=done["id"], existed=True))

            change(local, "blocked", message="Approve the package review?")
            blocked = post(2, "Cedar needs you", f"{folder}\nApprove the package review?")
            change(local, "blocked", message="Approve the dependency update?")
            replacement = post(3, "Cedar needs you", f"{folder}\nApprove the dependency update?", blocked["id"])
            require(blocked["id"] == replacement["id"], "replacement left two notifications for one tile")
            shot_desktop("blocked-replaced")
            change(local, "working")
            until("working withdraws notice", proc, lambda: take(4, "CloseNotification", id=blocked["id"], existed=True))

            focus(window, window.id)
            window.xdo("key", "ctrl+shift+o")
            window.xdo("type", "--clearmodifiers", "Release")
            until("Release in board switcher", proc, lambda: require(
                (state := switcher_state(window, window.capture())) and len(state["rows"]) == 1, "Release not found"))
            window.xdo("key", "Return")
            until("Release tab activated", proc, lambda: test_tab(window, window.capture(), 1))
            window.xdo("key", "ctrl+0")
            start = len(viewer_log.read_text())
            window.xdo("key", "ctrl+1")
            until("primary tab reactivated", proc, lambda: test_tab(window, window.capture(), 0))
            loaded(background, start)
            focus(window, aside)
            change(remote, "blocked", board=background)
            other = post(5, "Juniper needs you", "Release\nWaiting for your answer.")
            change(remote_other, "blocked", board=background, message="Should I archive the notes?")
            deleted = post(6, "Release notes needs you", "Release\nShould I archive the notes?")
            rpc(endpoint, "object.delete", board=background, id=remote_other["id"])
            until("deleting tile withdraws its notice", proc, lambda: take(7, "CloseNotification", id=deleted["id"], existed=True))
            test_tab(window, window.capture(), 0)

            window.xdo("mousemove", "--window", other["window"], 175, 49, "click", 1)
            until("default action was invoked", proc, lambda: take(8, "ActionInvoked", id=other["id"], action="default"))
            until("clicked notice was withdrawn", proc, lambda: take(9, "CloseNotification", id=other["id"], existed=True))
            until("X11 focused easl after click", proc, lambda: require(
                int(window.xdo("getwindowfocus")) == int(window.id), "easl not active"))

            def selected(image):
                tab = test_tab(window, image, 1)
                dock = prompt_dock_top(image, window.canvas_height)
                w, h = remote["frame"]["w"], remote["frame"]["h"]
                rect = ((window.width - w) / 2, (dock - h) / 2, w, h)
                x, y, _, _ = rect
                prompt = terminal_glyphs(image, (round(x + 4), round(y + TILE_HEADER), round(x + w - 4),
                                                 round(y + h - 4)), TERMINAL_PROMPT).histogram()[255]
                require(prompt > 3, "Juniper's terminal is not visible yet")
                for color in ("reveal", "ring", "selected"):
                    try:
                        return dict(**tab, **walkthrough_stop_pixels(image, rect, dock, color),
                                    tile=remote["id"], pty_prompt_pixels=prompt)
                    except AssertionError:
                        continue
                raise AssertionError("notification did not select and show Juniper")

            frame(window, receipt, "click-selected", selected, time.monotonic())
            save()
            require(len(rows()) == 10, f"unexpected notification calls: {rows()}")
            window.xdo("mousemove", "--window", window.id, 45, 80, "click", 1)
            window.quit()

        with launch("notice-suppressed", EASL_NO_ACTIVATE="1") as (window, proc, viewer_log):
            until("suppressed viewer started", proc, lambda: require(
                f"board.get loaded board={primary} " in viewer_log.read_text(), "board not loaded"))
            focus(window, aside)
            agent(local, "blocked", message="This notice must not post")
            until("suppressed viewer received lifecycle change", proc, lambda: require(
                viewer_log.read_text().count(f"board.get loaded board={primary} ") >= 2, "state not loaded"))
            time.sleep(.2)
            require(len(rows()) == 10, f"EASL_NO_ACTIVATE posted a notification: {rows()}")
            focus(window, window.id)
            window.quit()
        receipt["calls"] = rows()
        receipt["suppressed"] = ["initial snapshot", "reconnect snapshot", "focused", "EASL_NO_ACTIVATE=1"]
        save()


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
               "agent notifications on private X11", dict(ok=False, frames={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
