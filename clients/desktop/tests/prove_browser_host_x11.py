#!/usr/bin/env python3
"""Prove that the viewer draws live browser tiles with no Mac: an agent drives one through the `easl` CLI, a person
browses in it with pop-ups, files and dialogs, a second viewer shows it, and its logins outlive the app. On
private X11, easld and zmx, with a site and a file picker of its own; requires bun, Chrome and python3-dbus. Record PNGs
and receipt.json."""

import argparse
from contextlib import ExitStack, suppress
import http.server
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from urllib.parse import parse_qs, urlparse

sys.dont_write_bytecode = True

PORTAL, PICKER = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"

FIND_PAGE = """<!doctype html><title>Find proof</title>
<body style="font:20px sans-serif;margin:24px;background:#fff;color:#111">
<input id=search-outside-bar aria-label="Page input">
<p>Find this review</p>
<iframe id=near src=/find-frame></iframe>
<p id=last-match style="margin-top:900px">The other review</p>
<iframe id=far src="http://localhost:PORT/find-frame"></iframe>
<script>
window.foundFar = {};
addEventListener('message', event => {
  if (event.source === document.getElementById('far').contentWindow) window.foundFar = event.data;
});
</script>"""


def file_picker(answer, ready):
    """A desktop's file picker in which the user takes `answer`. It runs as a process of its own."""
    import dbus
    import dbus.lowlevel
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()

    class Desktop(dbus.service.Object):
        @dbus.service.method("org.freedesktop.portal.FileChooser", in_signature="ssa{sv}", out_signature="o",
                             sender_keyword="sender")
        def OpenFile(self, parent, title, options, sender):
            path = f"{PICKER}/request/{sender[1:].replace('.', '_')}/{options['handle_token']}"

            def taken():
                response = dbus.lowlevel.SignalMessage(path, "org.freedesktop.portal.Request", "Response")
                response.append(0, dict(uris=dbus.Array([answer.as_uri()], signature="s")), signature="ua{sv}")
                bus.send_message(response)

            GLib.idle_add(taken)
            return dbus.ObjectPath(path)

        @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
        def Get(self, interface, name):
            return dbus.UInt32(4)

    desktop = Desktop(dbus.service.BusName(PORTAL, bus=bus, do_not_queue=True), PICKER)
    ready.touch()
    GLib.MainLoop().run()
    del desktop


if len(sys.argv) > 1 and sys.argv[1] == "--picker":
    file_picker(*map(Path, sys.argv[2:]))
    sys.exit()

from PIL import Image

from prove_client_link_x11 import Proof
from prove_install_x11 import loopback
from prove_m14_x11 import DRAG
from prove_x11 import (
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, load_factor, owned_terminal_board, quiet, record, require, sha256,
    software_display, until,
)

ADDRESS_ROW = 28
# The user's own browser never says that a program drives it.
HOME_PAGE = """<!doctype html><title>Orders</title>
<body style="font:16px sans-serif;margin:24px;background:#fff;color:#111"><h1>Orders</h1>
<form action=/submit method=post><input id=name name=name aria-label=Name> <button id=send>Send</button></form>
<p><button id=sign onclick="open('/popup','sign','width=420,height=320')">Sign in</button>
<button id=ask onclick="said.textContent=prompt('Your name?','Ada')">Ask</button>
<a id=save href=/report.txt>Download</a> <a id=beside href=/other target=_blank>Beside</a>
<a id=mail href="mailto:ada@example.com">Mail</a> <a id=chat href="slack:channel" target=_blank>Chat</a></p>
<p><input id=file type=file aria-label=File></p>
<p id=said></p><p id=presses></p>
<script>
file.onchange = async () => { said.textContent = file.files[0].name + ': ' + await file.files[0].text() }
addEventListener('message', event => { said.textContent = 'signed in as ' + event.data })
addEventListener('mousedown', event => { presses.textContent += event.button })
</script>"""
# What a page of the user's own machine could ask for.
WANTED = """(async () => {
  const tried = async asked => { try { const got = await Promise.race([asked(), new Promise(done => setTimeout(done, 3000, 'waits'))])
    return typeof got === 'string' ? got : 'given' } catch (error) { return error.name || 'denied' } }
  const media = navigator.mediaDevices
  return {
    camera: await tried(() => media.getUserMedia({video: true})), microphone: await tried(() => media.getUserMedia({audio: true})),
    screen: typeof media.getDisplayMedia, clipboard: await tried(() => navigator.clipboard.readText()),
    place: await tried(() => new Promise((found, failed) => navigator.geolocation.getCurrentPosition(found, () => failed({})))),
    states: Object.fromEntries(await Promise.all(['camera', 'microphone', 'clipboard-read', 'geolocation', 'notifications'].map(
      async name => [name, (await navigator.permissions.query({name})).state]))),
  }
})()"""
PAGES = {
    "/": HOME_PAGE,
    "/daily": Path(__file__).with_name("browser_daily.html").read_text(),
    "/find-frame": """<!doctype html><p>Frame review</p><script>
setInterval(() => parent.postMessage({
  all: CSS.highlights.get('easl-find-all')?.size ?? 0,
  active: CSS.highlights.get('easl-find-current')?.size ?? 0,
}, '*'), 90);
</script>""",
    # It tells its site whether the browser believes that its user pressed something.
    "/user": "<!doctype html><title>User</title><button id=press>Press</button><script>"
             "setInterval(() => fetch('/pressed-' + navigator.userActivation.hasBeenActive), 50)</script>",
    "/other": "<!doctype html><title>Beside</title><h1>Beside</h1>",
    "/popup": "<!doctype html><title>Sign in</title><h1>Sign in</h1>"
              "<button id=ok onclick=\"opener.postMessage('ada', '*'); window.close()\">OK</button>",
    "/moves": """<!doctype html><title>Moves</title><body style="margin:0;background:#123">
<canvas id=c width=1400 height=900></canvas><script>
const pen = c.getContext('2d'); let n = 0
function step() {
  n++
  for (let i = 0; i < 60; i++) {
    pen.fillStyle = `hsl(${(n * 3 + i * 6) % 360} 80% 50%)`
    pen.fillRect(i * 97 % 1400, (n * 7 + i * 53) % 900, 80, 60)
  }
  window.frames_drawn = n
  requestAnimationFrame(step)
}
step()</script>""",
}


class Site(http.server.BaseHTTPRequestHandler):
    """A site with a form, a login, a download and a page that moves; it keeps what it was sent."""
    posts, cookies = [], []

    def log_message(self, *_):
        pass

    def answer(self, body, kind="text/html; charset=utf-8", headers=(), code=200):
        body = body.encode()
        self.send_response(code)
        for name, value in (("Content-Type", kind), ("Content-Length", str(len(body))), *headers):
            self.send_header(name, value)
        self.end_headers()
        # The page may be gone.
        with suppress(ConnectionError):
            self.wfile.write(body)

    def do_GET(self):
        path = urlparse(self.path).path
        self.cookies.append((path, self.headers.get("Cookie", "")))
        if path == "/login":
            return self.answer("<!doctype html><title>Welcome</title>Welcome", headers=(
                ("Set-Cookie", "user=ada; Max-Age=86400; HttpOnly"), ("Set-Cookie", "visit=1; HttpOnly")))
        if path == "/report.txt":
            return self.answer("Three orders.\n", "application/octet-stream",
                               (("Content-Disposition", 'attachment; filename="report.txt"'),))
        if path == "/browser-daily.txt":
            return self.answer("Download from the page.\n", "application/octet-stream",
                               (("Content-Disposition", 'attachment; filename="browser-daily.txt"'),))
        if path == "/find":
            return self.answer(FIND_PAGE.replace("PORT", str(self.server.server_port)))
        if path in PAGES:
            return self.answer(PAGES[path])
        self.answer("missing", code=404)

    def do_POST(self):
        sent = parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
        self.posts.append(sent)
        self.answer(f"<!doctype html><title>Sent</title><h1>Thanks, {sent['name'][0]}</h1>")


class Browsing(Proof):
    def agent_shell(self):
        """A terminal tile that keeps what the host tells an agent in it."""
        # The board's own shell ignores the command that a tile runs.
        (self.box.home / "proof-shell").write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
        self.shell = shell = self.box.scratch / "agent-env"
        self.call("object.create", board=self.board, type="terminal", frame=dict(x=0, y=0, w=300, h=200), props=dict(
            title="Agent", cwd=str(self.box.cwd),
            command=["/bin/sh", "-c", f"env -0 > {shell}.part && mv {shell}.part {shell}; exec sleep 100000"]))

    def as_agent(self):
        """Has the `easl` commands run as in that terminal."""
        told = self.wait("the agent's shell", lambda: (require(self.shell.exists(), "no shell"), self.shell.read_bytes())[1], 20)
        told = dict(line.split("=", 1) for line in told.decode().split("\0") if "=" in line)
        self.env.update({key: value for key, value in told.items() if key.startswith(("CMUX_", "EASL_"))},
                        EASL_SOCKET=str(self.endpoint))

    def browse(self, verb, tile, *args, fails=None):
        return self.easl("browser", verb, tile, *args, fails=fails)

    def eval(self, tile, script):
        return self.browse("eval", tile, "--script", script)["value"]

    def says(self, tile, text, where="said"):
        return self.wait(f"the page says {text}", lambda: require(
            (now := self.eval(tile, f"{where}.textContent")) == text, f"{where} is {now!r}"))

    def browsers(self):
        objects = self.call("board.get", board=self.board)["objects"]
        return {item["id"]: item for item in objects if item["type"] == "browser"}

    def spot(self, tile, selector, window=None, zoom=None):
        """Where the window shows the middle of an element of the page."""
        x, y = self.eval(tile, f"(() => {{ const r = document.querySelector({json.dumps(selector)}).getBoundingClientRect(); "
                               "return [r.x + r.width / 2, r.y + r.height / 2] })()")
        view, at = self.call("view.get", board=self.board)["viewport"], self.object(tile)["frame"]
        zoom = view["zoom"]
        return (round((at["x"] - view["rect"]["x"]) * zoom + 1 + x * zoom),
                round((at["y"] - view["rect"]["y"]) * zoom + 1 + (TILE_HEADER + ADDRESS_ROW + y) * zoom))

    def press(self, tile, selector, button=1):
        x, y = self.spot(tile, selector)
        self.window.xdo("mousemove", "--window", self.window.id, x, y, "click", button)

    def leave(self):
        """Give the keyboard back to the canvas."""
        self.key("ctrl+Escape")
        self.view(focused=None)


def asked_of(path):
    """How often the site was asked for a page."""
    return sum(asked == path for asked, _ in Site.cookies)


def drives(proof, site, identity):
    """An agent opens a page beside its terminal, reads it, fills in the form and sends it."""
    tile = proof.easl("browser", "open", site)["surface_id"]
    drawn = proof.wait("the viewer draws it", lambda: (
        props := proof.object(tile)["props"], require(props.get("drawingMachine", {}).get("id") == identity, f"{props}"))[0])
    proof.browse("wait", tile, "--load_state", "complete")
    outline = proof.browse("snapshot", tile, "--interactive")
    field = next(ref for ref, item in outline["refs"].items() if item["name"] == "Name")
    button = next(ref for ref, item in outline["refs"].items() if item["name"] == "Send")
    proof.browse("fill", tile, "--selector", f"@{field.lstrip('@')}", "--text", "Grace")
    proof.browse("click", tile, "--selector", f"@{button.lstrip('@')}")
    proof.browse("wait", tile, "--url_contains", "/submit")
    require(Site.posts == [dict(name=["Grace"])], f"the site got {Site.posts}")
    picture = proof.box.out / "page.png"
    proof.browse("screenshot", tile, "--out", picture)
    with Image.open(picture) as image:
        image.load()
        require(image.width > 300 and len(image.convert("RGB").getcolors(1 << 24)) > 8, f"an empty page of {image.size}")
        size = image.size
    proof.receipt["frames"].append("page.png")
    back = proof.browse("back", tile)
    require(urlparse(back["url"]).path == "/", f"back went to {back}")
    missing = proof.browse("click", tile, "--selector", "#nothing", fails="not_found")
    proof.passed("agent_drives", drawing_machine=drawn["drawingMachine"], outline=outline["snapshot"], screenshot=size,
                 no_such_element=missing)
    return tile


def denied(proof, tile, site):
    """A page gets nothing that the user would have to allow, and hears so at once."""
    # The browser takes it for as safe as one over https.
    proof.browse("navigate", tile, "--url", site.replace("127.0.0.1", "localhost"))
    proof.browse("wait", tile, "--load_state", "complete")
    got = proof.eval(tile, WANTED)
    states = got.pop("states")
    require(set(states.values()) == {"denied"}, f"the browser says {states}")
    require(all(got[name] == "NotAllowedError" for name in ("camera", "microphone", "clipboard"))
            and got["place"] == "denied" and got["screen"] == "undefined", f"a page got {got}")
    proof.browse("back", tile)
    proof.passed("denied", states=states, tried=got)


def looks_out(proof, tile):
    """A page finds the user's mouse, and a display and a window that have room for it."""
    hovers, *sides = proof.eval(tile, "[matchMedia('(hover: hover) and (pointer: fine)').matches, innerWidth, innerHeight, "
                                      "outerWidth, outerHeight, screen.width, screen.height]")
    require(hovers, "the page finds no mouse")
    page, window, display = sides[:2], sides[2:4], sides[4:]
    require(all(a <= b <= c for a, b, c in zip(page, window, display)), f"a page of {page} in a window of {window} on {display}")
    proof.passed("surroundings", page=page, window=window, display=display)


def looked_at(proof, site):
    """An agent that only looks is not taken for the user; one that presses is."""
    tile = proof.easl("browser", "open", f"{site}user")["surface_id"]
    proof.browse("wait", tile, "--selector", "#press")
    proof.browse("snapshot", tile)
    proof.browse("screenshot", tile, "--out", proof.box.scratch / "looked-at.png")
    now = asked_of("/pressed-false")
    proof.wait("the page tells", lambda: require(asked_of("/pressed-false") > now + 1 or asked_of("/pressed-true"), "nothing"))
    require(not asked_of("/pressed-true"), "a look counts as the user's press")
    proof.browse("click", tile, "--selector", "#press")
    proof.wait("the press counts", lambda: require(asked_of("/pressed-true"), "it does not"))
    proof.call("object.delete", board=proof.board, id=tile)
    # The board is laid out again without it.
    quiet_enough(proof)
    proof.passed("looked_at")


def types(proof, tile):
    """The user fills in the same form with the mouse and the keyboard."""
    proof.press(tile, "#name")
    # Back brought the agent's text back as well.
    proof.key("ctrl+a")
    proof.type("Mary Ann")
    proof.key("ctrl+a", "ctrl+c")
    # The page's answer and the system's clipboard take a moment, less than a hand does.
    quiet_enough(proof)
    proof.key("End", "ctrl+v")
    proof.wait("typed", lambda: require((now := proof.eval(tile, "document.querySelector('#name').value")) == "Mary AnnMary Ann", now))
    proof.shot("form")
    proof.key("Return")
    proof.wait("the form is sent", lambda: require(Site.posts[-1] == dict(name=["Mary AnnMary Ann"]), f"{Site.posts}"))
    # The site has the form a moment before the page that thanks for it is there to go back from.
    proof.browse("wait", tile, "--url_contains", "/submit")
    proof.key("alt+Left")
    proof.browse("wait", tile, "--selector", "#sign")
    proof.passed("user_types", posted=Site.posts[-1])


def finds_in_page(proof, tile, site):
    """Find reaches a long page and both kinds of frame; Esc leaves its form alone."""
    proof.browse("navigate", tile, "--url", f"{site}find")
    proof.browse("wait", tile, "--load_state", "complete")
    proof.press(tile, "#search-outside-bar")
    proof.key("ctrl+f")
    proof.type("review")
    def marks():
        return proof.eval(tile, """[
          CSS.highlights.get('easl-find-all')?.size ?? 0,
          near.contentWindow.CSS.highlights.get('easl-find-all')?.size ?? 0,
          foundFar.all ?? 0
        ]""")
    proof.wait("the browser marked every match, across origins", lambda: require((got := marks()) == [2, 1, 1], str(got)), 20)
    proof.shot("find-in-page")
    proof.key("shift+Return")
    proof.wait("previous wraps to the cross-origin frame", lambda: require(proof.eval(tile, "foundFar.active") == 1, "not the last match"))
    proof.key("Return")
    proof.wait("next wraps back to the top", lambda: require(proof.eval(tile, "scrollY") < 100, "did not return"))
    proof.key("Return", "Return")
    proof.wait("next goes to the match down the page", lambda: require(proof.eval(tile, "scrollY") > 500, "did not scroll"))
    proof.key("Escape")
    proof.wait("Escape removes the marks", lambda: require((got := marks()) == [0, 0, 0], str(got)))
    proof.type("page input")
    proof.wait("the page has its keys again", lambda: require(
        proof.eval(tile, "document.querySelector('input').value") == "page input", "input lost its keys"))
    proof.browse("navigate", tile, "--url", site)
    proof.browse("wait", tile, "--selector", "#sign")
    proof.passed("find_in_page", matches=4, frames=2)


def signs_in(proof, tile):
    """A login in a pop-up: a tile of its own beside the page, which hears from it and closes with it."""
    proof.press(tile, "#sign")
    known = {tile}
    popup = proof.wait("the pop-up is a tile", lambda: (
        new := set(proof.browsers()) - known, require(len(new) == 1, f"tiles {new}"))[0].pop())
    proof.browse("wait", popup, "--selector", "#ok")
    require(proof.eval(popup, "!!window.opener"), "the pop-up lost the page that opened it")
    page, beside = proof.object(tile)["frame"], proof.object(popup)["frame"]
    require(beside["x"] >= page["x"] + page["w"] or beside["y"] >= page["y"] + page["h"], f"the pop-up covers its page: {beside}")
    quiet_enough(proof)
    proof.shot("popup")
    proof.press(popup, "#ok")
    proof.says(tile, "signed in as ada")
    proof.wait("the pop-up is gone", lambda: require(popup not in proof.browsers(), "the tile stays"))
    proof.passed("popup", frame=beside)

    for button in (1, 2):
        loads = asked_of("/other")
        proof.press(tile, "#beside", button)
        other = proof.wait("a new tile", lambda: (
            new := set(proof.browsers()) - known, require(len(new) == 1, f"tiles {new}"))[0].pop())
        proof.wait("its title", lambda: require(proof.eval(other, "document.title") == "Beside", "no title"))
        quiet_enough(proof)
        require(set(proof.browsers()) == {*known, other}, f"one press made the tiles {set(proof.browsers()) - known}")
        require(asked_of("/other") == loads + 1, f"one press loaded the page {asked_of('/other') - loads} times")
        proof.call("object.delete", board=proof.board, id=other)
        proof.wait("it is gone", lambda: require(set(proof.browsers()) == known, "the tile stays"))
        # The board went to the new tile.
        quiet_enough(proof)
        proof.key("ctrl+9")
        quiet_enough(proof)
    proof.passed("new_tile", buttons=["left", "middle"])


def files(proof, tile):
    """A file goes up through the desktop's picker, and one comes down."""
    proof.press(tile, "#file")
    proof.says(tile, "order.txt: Two lamps.")
    proof.press(tile, "#save")
    saved = proof.box.home / "Downloads/report.txt"
    proof.wait("the download", lambda: require(saved.exists() and saved.read_text() == "Three orders.\n", "not saved"))
    proof.shot("download")
    proof.passed("files", up="order.txt", down=saved.name)


def bright(proof, blank, wanted=True):
    """Wait until the window shows the page, which is white at `blank` and which a dialog of the app dims."""
    proof.wait("the page in view" if wanted else "a dialog over the page", lambda: require(
        (min(proof.window.capture().getpixel(blank)) > 200) == wanted, "the window looks as it did"), 20)


def asked(proof, tile, element):
    """Press what makes the app ask, and wait for its dialog. Returns where the page is white without one."""
    # A page that asks answers nothing else meanwhile.
    blank = proof.spot(tile, "h1")
    bright(proof, blank)
    proof.press(tile, element)
    bright(proof, blank, False)
    return blank


def answers(proof, tile):
    """A page asks, and the user answers in the app's own dialog."""
    asked(proof, tile, "#ask")
    proof.shot("dialog")
    proof.key("ctrl+a")
    proof.type("Lovelace")
    proof.key("Return")
    proof.says(tile, "Lovelace")
    proof.passed("dialog", answer="Lovelace")


def links(proof, tile, opened):
    """A link of another app asks first, opens once, and leaves the page as it was."""
    for link, url, key, there in (
        ("#mail", "mailto:ada@example.com", "Escape", []), ("#chat", "slack:channel", "Escape", []),
        ("#mail", "mailto:ada@example.com", "Return", ["mailto:ada@example.com"]),
        ("#chat", "slack:channel", "Return", ["mailto:ada@example.com", "slack:channel"]),
    ):
        before = opened.read_text().split()
        blank = asked(proof, tile, link)
        quiet_enough(proof)
        require(opened.read_text().split() == before, f"{url} opened before the user answered")
        if link == "#mail" and key == "Escape":
            proof.shot("link")
        proof.key(key)
        bright(proof, blank)
        proof.wait(f"{url} after {key}", lambda: require(opened.read_text().split() == there, opened.read_text()))
    require(set(proof.browsers()) == {tile}, "a link of another app left a tile")
    proof.press(tile, "#name")
    proof.key("ctrl+a")
    proof.type("still here")
    proof.wait("the page takes keys", lambda: require(
        (now := proof.eval(tile, "document.querySelector('#name').value")) == "still here", now))
    proof.passed("app_links", opened=there)


def daily(proof, tile, site, opened):
    """The system clipboard, fullscreen, site permissions and download destination are the user's."""
    proof.browse("navigate", tile, "--url", f"{site}daily")
    proof.browse("wait", tile, "--load_state", "complete")
    quiet_enough(proof)

    def clipboard(mime, selection="clipboard"):
        return proof.box.run("xclip", "-o", "-selection", selection, "-t", mime, env=proof.window.env).stdout

    for button, mime, expected in (
        ("#text", "UTF8_STRING", b"From the page"),
        ("#html", "text/html", b"<b>Bold from the page</b>"),
        ("#legacy", "UTF8_STRING", b"Field copy"),
    ):
        proof.press(tile, button)
        proof.wait(f"{button} reaches the desktop", lambda: require(expected in clipboard(mime), f"missing {mime} from {button}"))

    proof.press(tile, "#field")
    proof.key("ctrl+a")
    proof.type("Cut from the field")
    proof.key("ctrl+a", "ctrl+x")
    proof.wait("Cut empties the field", lambda: require(proof.eval(tile, "field.value") == "", "the field was not cut"))
    proof.wait("Cut puts the text on the desktop", lambda: require(clipboard("UTF8_STRING") == b"Cut from the field", "no cut text"))
    proof.key("ctrl+v")
    proof.wait("Paste restores the cut text", lambda: require(proof.eval(tile, "field.value") == "Cut from the field", "no paste"))
    proof.press(tile, "#read")
    proof.wait("a read needs a paste", lambda: require(proof.eval(tile, "result.read ?? null") == "NotAllowedError", "a page read the clipboard"))

    proof.press(tile, "#image")

    def copied_image():
        png = clipboard("image/png")
        require(png.startswith(b"\x89PNG"), "the desktop has no PNG")
        with Image.open(io.BytesIO(png)) as picture:
            require(picture.convert("RGB").getpixel((12, 12)) == (210, 52, 80), "not the page's picture")
        return png

    proof.wait("the page's image on the desktop", copied_image)
    proof.press(tile, "#editor")
    proof.key("ctrl+a", "ctrl+v")
    has_image = lambda: proof.eval(tile, "!!document.querySelector('#editor img')")
    proof.wait("Ctrl+V pastes an image", lambda: require(has_image(), "no image in the editor"))
    proof.key("ctrl+a", "ctrl+c")
    proof.wait("Ctrl+C preserves the image", lambda: require(b"<img" in clipboard("text/html"), "no rich copy"))
    proof.key("ctrl+a", "ctrl+x")
    proof.wait("Ctrl+X cuts the image", lambda: require(not has_image(), "the image stays"))
    proof.key("ctrl+v")
    proof.wait("Ctrl+V pastes the rich selection", lambda: require(has_image(), "no image after cutting"))
    require(proof.eval(tile, "pastes.every(p => p.trusted) && pastes.some(p => p.types.includes('Files'))"),
            "the editor did not get a native image paste")

    proof.press(tile, "#field")
    proof.key("ctrl+a")
    proof.wait("page selection on PRIMARY", lambda: require(clipboard("UTF8_STRING", "primary") == b"Cut from the field", "no primary selection"))
    primary = proof.box.scratch / "primary.txt"
    primary.write_text("Middle paste")
    with proof.box.child("primary", "xclip", "-quiet", "-selection", "primary", primary, env=proof.window.env):
        proof.wait("desktop owns PRIMARY", lambda: require(clipboard("UTF8_STRING", "primary") == b"Middle paste", "not selected"))
        proof.press(tile, "#editor", 2)
        proof.wait("Middle click pastes PRIMARY", lambda: require(
            "Middle paste" in proof.eval(tile, "editor.textContent"), "the browser used its private selection"))
    proof.shot("daily-clipboard")
    proof.passed("daily_clipboard", text=True, html=True, png=True, primary=True, unasked_read="denied")

    proof.press(tile, "#fullscreen")
    proof.wait("the page fills its own viewport", lambda: require(proof.eval(tile, """(() => {
        const full = document.fullscreenElement;
        return full?.id === 'stage' && full.clientWidth === innerWidth && full.clientHeight === innerHeight;
    })()"""), "not fullscreen in the tile"))
    proof.shot("daily-fullscreen")
    proof.key("Escape")
    proof.wait("Esc leaves fullscreen", lambda: require(proof.eval(tile, "!document.fullscreenElement"), "still fullscreen"))
    proof.passed("daily_fullscreen", entered=True, left=True)

    # The permission bar overlays the bottom of this tile, not the board or the page's DOM.
    view, frame = proof.call("view.get", board=proof.board)["viewport"], proof.object(tile)["frame"]
    z, rect = view["zoom"], view["rect"]
    sample = (round((frame["x"] + frame["w"] / 2 - rect["x"]) * z),
              round((frame["y"] + frame["h"] - rect["y"] - 17) * z))
    bright(proof, sample)
    proof.press(tile, "#media")
    proof.wait("the tile asks for devices", lambda: require(max(proof.window.capture().getpixel(sample)) < 160, "no permission bar"))
    proof.shot("daily-permission")
    proof.key("Tab", "Return")
    proof.wait("allowed devices reach the page", lambda: require(proof.eval(tile, "result.media ?? null") == "audio,video", "no camera or microphone"))
    bright(proof, sample)
    proof.press(tile, "#location")
    proof.wait("the tile asks for location", lambda: require(max(proof.window.capture().getpixel(sample)) < 160, "no location bar"))
    proof.key("Return")
    proof.wait("location was refused", lambda: require(proof.eval(tile, "result.location ?? null") == 1, "the page did not hear no"))
    proof.eval(tile, "delete result.location")
    proof.press(tile, "#location")
    proof.wait("the location answer is remembered", lambda: require(proof.eval(tile, "result.location ?? null") == 1, "it asked twice"))
    proof.passed("daily_permissions", media="audio,video", location="denied")

    folder = proof.box.home / "Downloads"
    original = folder / "browser-daily.txt"
    original.write_text("Keep this.\n")
    proof.press(tile, "#download")
    saved = folder / "browser-daily 2.txt"
    proof.wait("the second file is saved", lambda: require(saved.exists() and saved.read_text() == "Download from the page.\n", "not saved"))
    require(original.read_text() == "Keep this.\n", "the original was overwritten")
    proof.shot("daily-download")
    count = len(opened.read_text().splitlines())
    proof.key("alt+Return")
    proof.wait("the notice opened the Downloads folder", lambda: require(
        opened.read_text().splitlines()[count:] == [str(folder)], "the folder was not opened"))
    proof.passed("daily_download", filename=saved.name, kept_original=True, opened_folder=True)

    x, y = proof.spot(tile, "#select")
    proof.press(tile, "#select")
    proof.wait("an anchored list is below the field", lambda: require(
        max(proof.window.capture().getpixel((x, y + 20))) < 160, "the list did not open below its field"))
    proof.shot("daily-select")
    proof.key("Down", "Return")
    proof.wait("Down skips the disabled option", lambda: require(
        proof.eval(tile, "document.querySelector('#select').value") == "Second", "Down missed Second"))
    proof.press(tile, "#select")
    proof.key("t", "Escape")
    require(proof.eval(tile, "document.querySelector('#select').value") == "Second", "Escape changed the choice")
    proof.press(tile, "#select")
    proof.key("t", "Return")
    proof.wait("first letters move through the list", lambda: require(
        proof.eval(tile, "document.querySelector('#select').value") == "Third", "t missed Third"))
    proof.press(tile, "#multi-two")
    proof.wait("multiple lists work in the page", lambda: require(
        proof.eval(tile, "document.querySelector('#multi').value") == "Two", "no native multiple selection"))
    proof.passed("daily_select", anchored=True, skips_disabled=True, typeahead=True, multiple=True)

    proof.press(tile, "#spellcheck")
    proof.key("Menu", "Escape")
    proof.wait("the page has the context menu key", lambda: require(proof.eval(tile, "window.menuKey ?? false"), "board took Menu"))
    desktop_files(proof, tile)
    proof.browse("navigate", tile, "--url", site)
    proof.browse("wait", tile, "--selector", "#sign")


def desktop_files(proof, tile):
    """A real XDND drag either gives the page readable files or goes back to the board."""
    win = proof.window

    def board():
        return proof.call("board.get", board=proof.board)

    original = board()
    root = Path(original["root"])
    good, refused = root / "accepted-drop.txt", root / "refused-drop.txt"
    good.write_text("This came from the desktop.")
    refused.write_text("The page said no.")
    gate = proof.box.scratch / "desktop-drop-gate"

    def drag(spot, file, action, inspect=None):
        x, y = proof.spot(tile, spot)
        win.xdo("mousemove", "--window", win.id, x, y)
        geometry = dict(line.split("=") for line in win.xdo("getwindowgeometry", "--shell", win.id).decode().split())
        at = f"{int(geometry['X']) + x},{int(geometry['Y']) + y}"
        gate.unlink(missing_ok=True)
        with proof.box.child("desktop-files", sys.executable, "-c", DRAG, win.id, at, file,
                             env={**win.env, "EASL_PROOF_DND_GATE": str(gate)}) as (source, log):
            if inspect:
                inspect((x - 43, y + 6))
            gate.write_text(action)
            require(source.wait(timeout=8) == 0, log.read_text())

    def highlight(sample):
        def painted():
            r, g, b = proof.window.capture().getpixel(sample)[:3]
            require(g > r + 35 and g > b + 20, "the page didn't draw its drop highlight")
        proof.wait("page draws its drag highlight", painted)

    drag("#drop", good, "leave", highlight)
    proof.wait("leaving the tile clears its highlight", lambda: require(
        proof.eval(tile, "!document.querySelector('#drop').classList.contains('over')"), "stuck drag highlight"))

    def look(sample):
        highlight(sample)
        proof.shot("daily-file-drag")
    drag("#drop", good, "drop", look)
    proof.wait("the page reads real file bytes", lambda: require(
        proof.eval(tile, "result.dropped ?? null") == [[good.name, good.read_text()]], "the page didn't get its file"))
    require(proof.eval(tile, "result.hiddenOnHover"), "the page could read files before the drop")

    drag("#dropinput", good, "drop")
    proof.wait("a native file field accepts the drop", lambda: require(
        proof.eval(tile, "result.fieldDrop ?? null") == good.read_text(), "file field didn't get the file"))

    drag("#refuse", refused, "drop")
    known = {obj["id"] for obj in original["objects"]}
    def new_tile():
        added = [obj for obj in board()["objects"] if obj["id"] not in known]
        require(len(added) == 1 and added[0]["props"].get("path") == refused.name, f"board added {added}")
        return added[0]["id"]
    added = proof.wait("a refused file opens on the board", new_tile)
    require(proof.eval(tile, "document.title") == "Daily browser", "Chrome navigated to the file")
    proof.call("object.delete", board=proof.board, id=added)
    proof.wait("the board is back to its original tiles", lambda: require(
        {obj["id"] for obj in board()["objects"]} == known, "the board still has the refused file"))
    # Opening the refused file brings that Code tile into view.
    quiet_enough(proof)
    proof.key("ctrl+9")
    quiet_enough(proof)
    proof.passed("daily_file_drop", page=True, native_input=True, still_protected_on_hover=True, leaves=True, board_fallback=True)


def changes_profile(proof, tile):
    """A tile that names another profile has its sign-ins at once, and the first one's when it names that again."""
    for name, signed_in in (("work", False), ("", True)):
        known = len(Site.cookies)
        proof.call("object.update", board=proof.board, id=tile, props=dict(profile=name))
        sent = proof.wait(f"the page in the profile {name!r}", lambda: (
            rows := [cookie for path, cookie in Site.cookies[known:] if path == "/"], require(rows, "no request"))[0], 20)
        require(len(sent) == 1 and ("user=ada" in sent[0]) == signed_in, f"the profile {name!r} sent the cookies {sent}")
        proof.wait("it draws", lambda: require(proof.eval(tile, "document.title") == "Orders", "not loaded"), 20)
        quiet_enough(proof)
        bright(proof, proof.spot(tile, "h1"))
    proof.passed("another_profile")


def behind(proof, tile, second):
    """An agent's wait ends with its tile, also on a board that is in a tab behind."""
    other = proof.call("board.open", root=str(second))["board"]
    proof.box.identities[other] = "<second-board>"
    proof.leave()
    beside = proof.easl("browser", "open", proof.object(tile)["props"]["url"])["surface_id"]
    proof.browse("wait", beside, "--load_state", "complete")
    with proof.start("browser", "wait", beside, "--selector", "#never", "--timeout_ms", 60000) as waits:
        try:
            proof.key("ctrl+shift+o")
            proof.type(second.name)
            quiet_enough(proof)
            proof.key("Return")
            proof.wait("second board is shown", lambda: require(
                proof.call("view.get", board=other)["visible"] and not proof.call("view.get", board=proof.board)["visible"],
                "the second tab is not in front"))
            require(waits.poll() is None, "the wait ended with its board out of view")
            proof.call("object.delete", board=proof.board, id=beside)
            started = time.monotonic()
            _, error = waits.communicate(timeout=20)
            ended = round(time.monotonic() - started, 2)
        except BaseException:
            waits.kill()
            raise
    require(waits.returncode == 1 and error.startswith("not_found: "), f"the wait ended with {error!r}")
    proof.key("ctrl+1")
    proof.view(visible=True)
    proof.passed("tab_behind", ended_s=ended, error=error.strip())


def moves(proof, tile, site):
    """A page draws all the time. `view.get` is answered by the app's own thread, so the most that this thread ran before
    an answer is the longest that the page can keep it. `max_ms` is the slowest answer without the time in which that
    thread, easld or this script waited for a CPU: on a busy machine the wait of another thread is still in it. The best
    of a few windows counts."""
    proof.browse("navigate", tile, "--url", f"{site}moves")
    proof.wait("it moves", lambda: require(proof.eval(tile, "window.frames_drawn") > 30, "no frames"))
    waits = [Path(f"/proc/{pid}/schedstat") for pid in (proof.window.process.pid, proof.daemon, os.getpid())]

    def waited():
        return sum(int(stat.read_text().split()[1]) for stat in waits) / 1e6

    def ran():
        return int(waits[0].read_text().split()[0]) / 1e6

    windows = []
    for _ in range(8):
        shown, started, trips, bursts = proof.eval(tile, "window.frames_drawn"), time.monotonic(), [], []
        with socket.socket(socket.AF_UNIX) as wire, wire.makefile("rwb") as stream:
            wire.connect(str(proof.endpoint))
            while time.monotonic() < started + 2:
                held, busy, sent = waited(), ran(), time.perf_counter()
                stream.write(json.dumps(dict(id="1", method="view.get", params=dict(board=proof.board))).encode() + b"\n")
                stream.flush()
                require(json.loads(stream.readline())["ok"], "view.get failed")
                trip = (time.perf_counter() - sent) * 1000
                trips.append(max(0., trip - (waited() - held)))
                bursts.append(ran() - busy)
                time.sleep(.002)
        trips.sort()
        frames = proof.eval(tile, "window.frames_drawn") - shown
        windows.append(dict(answers=len(trips), p50_ms=round(trips[len(trips) // 2], 2), max_ms=round(trips[-1], 1),
                            max_cpu_ms=round(max(bursts), 1),
                            page_fps=round(frames / (time.monotonic() - started), 1)))
        if windows[-1]["max_cpu_ms"] < 50 and len(windows) > 2:
            break
    proof.window.capture().save(proof.box.out / "moves.png")
    proof.receipt["frames"].append("moves.png")
    best = min(windows, key=lambda window: window["max_cpu_ms"])
    proof.receipt["cases"]["moves"] = dict(windows=windows, best=best)
    proof.save()
    busy = load_factor()
    require(best["max_cpu_ms"] < 50 and best["p50_ms"] < 50 * busy and best["page_fps"] > 15 / busy, f"the app's thread was away: {windows}")
    proof.browse("back", tile)


def watched(proof, tile, viewer, display, env, link, stack):
    """Another viewer shows the page, as any browser tile of another machine, and its user can press and type in it."""
    config = proof.box.home / "second-config"
    config.mkdir()
    first, env = proof.window, dict(env, EASL_DESKTOP_CONFIG_DIR=str(config))
    proof.eval(tile, "presses.textContent = ''")
    with proof.box.child("second-viewer", viewer, *link, env=env) as (guest, log):
        proof.window = Window(proof.box, display, guest)
        until("board ready", guest, lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
        proof.window.xdo("windowraise", proof.window.id, "windowfocus", proof.window.id)

        # Two presses on a tile that shows nothing yet open its details.
        blank = proof.spot(tile, "h1")
        bright(proof, blank)
        proof.press(tile, "h1")
        proof.wait("a press from the second viewer", lambda: require(
            proof.eval(tile, "presses.textContent"), "the press did not arrive"))
        proof.press(tile, "#name")
        proof.key("ctrl+a")
        proof.type("from afar")
        proof.wait("keys from the second viewer", lambda: require(
            (now := proof.eval(tile, "document.querySelector('#name').value")) == "from afar", now))
        quiet_enough(proof)
        bright(proof, blank)
        proof.shot("second-viewer")
        proof.box.stop(guest)
    proof.window = first
    require(proof.eval(tile, "document.title") == "Orders", "the page went with the second viewer")
    proof.passed("second_viewer", presses=True, types=True)


def quiet_enough(proof):
    """The page's own pictures arrive a moment after the tile."""
    quiet(proof.window.process, timeout=20)


def leaves(proof, profiles):
    """The app and its browsers quit together."""
    proof.leave()
    started = time.monotonic()
    proof.window.quit()
    proof.window = None

    def gone():
        for entry in Path("/proc").glob("[0-9]*/cmdline"):
            try:
                command = entry.read_bytes()
            except OSError:
                continue
            require(str(profiles).encode() not in command, "a browser outlives the app")

    deadline = time.monotonic() + 12
    while True:
        try:
            return gone() or round(time.monotonic() - started, 2)
        except AssertionError:
            if time.monotonic() > deadline:
                raise
            time.sleep(.05)


def journey(box, viewer, easld, receipt, save, *, zmx, bun):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "EASL_CAPTURE_VIEWER_LIB_DIR", "EASL_BROWSER"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE", "DATA"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    loopback()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    site = f"http://127.0.0.1:{server.server_port}/"
    config, profiles = box.home / "desktop-config", box.home / "xdg-data/easl-desktop/browser"
    config.mkdir()
    upload = box.home / "order.txt"
    upload.write_text("Two lamps.")
    second, tools, opened = box.scratch / "second", box.scratch / "tools", box.scratch / "opened"
    second.mkdir()
    tools.mkdir()
    opened.touch()
    # What the desktop opens a link of another app with, and a browser with a camera and a microphone to refuse.
    browser = box.env.get("EASL_BROWSER") or next(filter(None, map(shutil.which, (
        "google-chrome-stable", "google-chrome", "chromium", "chromium-browser"))))
    for name, script in (("xdg-open", f'echo "$1" >> {shlex.quote(str(opened))}'), ("browser", " ".join(
            ("exec", shlex.quote(browser), "--use-fake-device-for-media-stream", '"$@"')))):
        (tools / name).write_text(f"#!/bin/sh\n{script}\n")
        (tools / name).chmod(0o755)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, _ = host
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        display, env = software_display(box, stack)
        address, ready = f"unix:path={box.scratch / 'bus'}", box.scratch / "picker-ready"
        env = dict(env, PATH=os.pathsep.join((str(tools), str(zmx.parent), env["PATH"])), ZMX_DIR=str(namespace),
                   EASL_BROWSER=str(tools / "browser"),
                   EASL_DESKTOP_CONFIG_DIR=str(config), DBUS_SESSION_BUS_ADDRESS=address)
        bus, _ = stack.enter_context(box.child("bus", "dbus-daemon", "--session", "--nofork", "--nopidfile", f"--address={address}"))
        until("private bus", bus, lambda: require((box.scratch / "bus").is_socket(), "bus not ready"))
        picker, _ = stack.enter_context(box.child("picker", "/usr/bin/python3", Path(__file__).resolve(), "--picker",
                                                  upload, ready, env=env))
        until("private file picker", picker, lambda: require(ready.exists(), "file picker not ready"))

        proof = Browsing(box, endpoint, board, bun, receipt, save)
        proof.daemon = daemon.pid
        proof.agent_shell()
        link = ("--socket", endpoint, "--board", board, "--no-recent")
        with box.child("viewer", viewer, *link, env=env) as (proc, log):
            proof.window = Window(box, display, proc)
            until("live board ready", proc, lambda: require("board.get loaded " in log.read_text(), "board not loaded"))
            first, = proof.attached("the viewer is the host's one client", [board])
            require("browser.call" in first["serves"], f"attached as {first}")
            proof.as_agent()

            tile = drives(proof, site, first["identity"])
            looks_out(proof, tile)
            denied(proof, tile, site)
            looked_at(proof, site)
            proof.key("ctrl+9")
            quiet_enough(proof)
            types(proof, tile)
            finds_in_page(proof, tile, site)
            signs_in(proof, tile)
            files(proof, tile)
            answers(proof, tile)
            links(proof, tile, opened)
            daily(proof, tile, site, opened)
            watched(proof, tile, viewer, display, env, link, stack)
            for url in (f"{site}login", site):
                proof.browse("navigate", tile, "--url", url)
                proof.wait("the board knows", lambda: require(proof.object(tile)["props"]["url"] == url, "another address"))
            changes_profile(proof, tile)
            behind(proof, tile, second)
            left = leaves(proof, profiles)
        for path in (profiles, *profiles.iterdir()):
            require(path.stat().st_mode & 0o777 == 0o700, f"others can read {path}")
        Site.cookies.clear()
        with box.child("viewer-again", viewer, *link, env=env) as (proc, _):
            proof.window = Window(box, display, proc)
            sent = proof.wait("the page is back, signed in", lambda: (
                rows := [cookie for path, cookie in Site.cookies if path == "/"], require(rows, "no request"))[0][0], 20)
            require("user=ada" in sent and "visit=1" in sent, f"the page came back with the cookies {sent!r}")
            proof.wait("it draws", lambda: require(proof.eval(tile, "document.title") == "Orders", "not loaded"), 20)
            remembered = proof.eval(tile, "Promise.all(['camera','microphone','geolocation'].map(async name => (await navigator.permissions.query({name})).state))")
            require(remembered == ["granted", "granted", "denied"], f"the profile forgot its decisions: {remembered}")
            quiet_enough(proof)
            proof.shot("again")
            proof.passed("restart", cookies=sorted(sent.split("; ")), quit_s=left)
            moves(proof, tile, site)
            proof.window.quit()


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
               "The viewer draws browser tiles", dict(ok=False, frames=[], cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
