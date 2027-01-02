#!/usr/bin/env python3
"""Check inline attachments in a private 2x X11 viewer, on a local socket and a private OpenSSH host."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shlex
import sys

from PIL import Image, ImageChops

sys.dont_write_bytecode = True
from prove_host_ports_x11 import TARGET, far_host
from prove_x11 import Sandbox, Window, card, isolate, require, rpc, scratch_dir, seed, sha256, software_display, until

COLORS = ((242, 77, 35), (63, 177, 95), (37, 164, 211), (215, 92, 191))
REGENERATED = (243, 206, 51)
TALL = (141, 113, 234)
LOCAL = (32, 214, 151)
NOTE = "obj_attachments"


def bounds(image, rgb):
    bands = [band.point([255 * (abs(level - goal) <= 4) for level in range(256)])
             for band, goal in zip(image.split(), rgb)]
    return ImageChops.multiply(bands[0], ImageChops.multiply(bands[1], bands[2])).getbbox()


def chart(path, color, size=(1600, 205)):
    writable = path.with_suffix(".new")
    Image.new("RGB", size, color).save(writable, format="PNG")
    writable.replace(path)


def host(stack, box, easld, name, cards):
    root = box.cwd / name
    root.mkdir()
    id = seed(box.home, root, cards)
    endpoint = box.scratch / f"{name}.sock"
    stack.enter_context(box.daemon(name, easld, endpoint))
    require(rpc(endpoint, "board.open", root=str(root), select=True)["board"] == id, name)
    return root, id, endpoint


def painted(window, out, name, colors, absent=()):
    def frame():
        shot = window.capture()
        boxes = [bounds(shot, color) for color in colors]
        require(all(box is not None for box in boxes), f"{name}: attachment boxes {boxes}")
        require(not any(bounds(shot, color) for color in absent), f"{name}: stale attachment pixels")
        return shot, boxes

    shot, boxes = until(name, window.process, frame)
    shot.save(out / f"{name}.png")
    return boxes


def hide(window, color):
    for _ in range(2):
        window.xdo("keydown", "space", "mousemove", 80, 760, "mousedown", 1,
                   "mousemove", 1830, 760, "mouseup", 1, "keyup", "space")
    until("note outside the viewport", window.process, lambda: require(
        bounds(window.capture(), color) is None, "the note is still in view"))


def show(window):
    window.xdo("key", "--delay", 100, "Home", "4", "mousemove", 0, window.height - 2)


def run(viewer, easld, out, remote):
    with scratch_dir(Path("/data/tmp")) as scratch, ExitStack() as stack:
        box = stack.enter_context(Sandbox(scratch, out))
        (box.home / "get-started.json").write_text('{"dismissed":true}')
        (box.home / "ui-settings.json").write_text('{"desktopNoticeClosed":true}')
        scratch_local = scratch / "local"
        scratch_local.mkdir()
        local = stack.enter_context(Sandbox(scratch_local, out))
        local_card = card(NOTE, "note", (0, 0, 640, 200), 1, 1, markdown="![On this machine](chart0.png)")
        local_root, local_id, local_endpoint = host(stack, local, easld, "local", [local_card])
        chart(local_root / "chart0.png", LOCAL)

        markdown = "# Charts\n\n" + "\n\n".join(f"![Chart {i}](chart{i}.png)" for i in range(4))
        suite = card(NOTE, "note", (0, 0, 640, 455), 1, 1, markdown=markdown)
        slow = [card(f"obj_slow_{i}", "note", (x, 350, 100, 80), i + 2, 1, markdown="Waiting")
                for i, x in enumerate((-108, 648))]
        root, id, endpoint = host(stack, box, easld, "charts", [suite, *slow])
        for i, color in enumerate(COLORS[:3]):
            chart(root / f"chart{i}.png", color)

        display, env = software_display(box, stack, (2000, 1460))
        env = dict(env, GPUI_X11_SCALE_FACTOR="2", EASL_SOCKET=str(local_endpoint),
                   EASL_BROWSER=str(scratch / "disabled-browser"))
        access = ("--socket", endpoint)
        transient = scratch / "transient"
        slow_reads = scratch / "slow-reads"
        slow_host = scratch / "slow-host"
        if remote:
            _, bin_dir, keys, _ = stack.enter_context(far_host(box))
            wrapper = bin_dir / "ssh"
            wrapper.write_text(f'''#!/bin/sh
for command; do :; done
case $command in
  *'exec head -c'*chart0.png*)
    if [ ! -e {shlex.quote(str(transient))} ]; then
      touch {shlex.quote(str(transient))}
      exit 255
    fi ;;
  *'exec head -c'*slow*.png*)
    printf '%s\\n' "$$" >> {shlex.quote(str(slow_reads))}
    exec /usr/bin/ssh -F {shlex.quote(str(keys / 'ssh_config'))} {shlex.quote(TARGET)} \
      "printf . >> {shlex.quote(str(slow_host))}; IFS= read -r start || exit 0; $command"
    ;;
esac
exec /usr/bin/ssh -F {shlex.quote(str(keys / 'ssh_config'))} "$@"
''')
            env["PATH"] = f"{bin_dir}:{env['PATH']}"
            access = ("--ssh", TARGET, "--host-socket", endpoint)

        with box.child("viewer", viewer, *access, "--board", id, "--no-recent", env=env) as (proc, log):
            window = Window(box, display, proc, scale=2)
            until("charts board loaded", proc, lambda: require(f"board.get loaded board={id} " in log.read_text(), id))
            show(window)
            initial = painted(window, out, "01-initial", COLORS[:3], COLORS[3:])
            require(initial[0][2] - initial[0][0] >= 1200, f"not a 640pt 2x note: {initial}")
            if remote:
                require(transient.exists(), "the note's first SSH file read did not fail")

            chart(root / "chart3.png", COLORS[3])
            hide(window, COLORS[0])
            show(window)
            four = painted(window, out, "02-late-chart", COLORS)
            saved = rpc(endpoint, "object.update", board=id, id=NOTE, rev=1,
                        props=dict(markdown=markdown.replace("# Charts", "# Charts\n\nSaved text above the same charts.")))

            def edited():
                shot = window.capture()
                current = [bounds(shot, color) for color in COLORS]
                if not all(current):
                    raise RuntimeError(f"saved text flashed an attachment label: {current}")
                require(current[0][1] > four[0][1] + 10, "saved text not drawn yet")
                return shot

            until("the saved text and all four pictures", proc, edited).save(out / "03-saved-text.png")
            chart(root / "chart0.png", REGENERATED)
            hide(window, COLORS[0])
            show(window)
            painted(window, out, "04-regenerated", (REGENERATED, *COLORS[1:]), COLORS[:1])
            chart(root / "tall.png", TALL, (720, 1800))
            rpc(endpoint, "object.update", board=id, id=NOTE, rev=saved["object"]["rev"],
                props=dict(markdown="![Tall chart](tall.png)"))
            [tall] = painted(window, out, "05-tall", (TALL,), (REGENERATED, *COLORS))
            require(tall[2] - tall[0] >= 1200 and tall[3] - tall[1] > 512, f"not a tall 640pt 2x note: {tall}")

            if remote:
                for i, note in enumerate(slow):
                    chart(root / f"slow{i}.png", COLORS[0])
                    rpc(endpoint, "object.update", board=id, id=note["id"], rev=1,
                        props=dict(markdown=f"![Slow chart](slow{i}.png)"))

                def pending(count):
                    require(slow_reads.exists(), "no slow SSH reads started")
                    pids = [int(line) for line in slow_reads.read_text().splitlines()]
                    require(len(pids) == count and all(Path(f"/proc/{pid}").exists() for pid in pids[-2:]),
                            f"active reads: {pids}")
                    require(slow_host.exists() and slow_host.read_text() == "." * count, "the reads have not reached sshd")
                    return pids[-2:]

                def reaped(pids):
                    require(not any(Path(f"/proc/{pid}").exists() for pid in pids), "an obsolete file read still lives")

                pids = until("both SSH file slots occupied", proc, lambda: pending(2))
                hide(window, TALL)
                until("hidden SSH file processes reaped", proc, lambda: reaped(pids), timeout=4)
                show(window)
                pids = until("the returned notes occupy both SSH file slots", proc, lambda: pending(4))
                window.xdo("key", "--delay", 35, "ctrl+alt+super+o", "Return", "Return")
                until("local board loaded", proc, lambda: require(
                    f"board.get loaded board={local_id} " in log.read_text(), "local board not loaded"))
                show(window)
                painted(window, out, "06-local-after-cancel", (LOCAL,), (*COLORS, REGENERATED, TALL))
                until("obsolete SSH file processes reaped", proc, lambda: reaped(pids), timeout=4)
            window.quit()
        receipt = dict(viewer=sha256(viewer), easld=sha256(easld), ssh=remote, scale=2, initial=initial, four=four, tall=tall)
        (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("viewer", type=Path)
    parser.add_argument("easld", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--ssh", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    isolate()
    run(args.viewer.resolve(), args.easld.resolve(), args.out.resolve(), args.ssh)


if __name__ == "__main__":
    main()
