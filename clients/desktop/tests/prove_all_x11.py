#!/usr/bin/env python3
"""Run the X11 proofs of a viewer and print one line for each: PASS, FAIL with the step it stopped at, or SKIP with why.
On a busy machine one that fails runs once more. Each keeps its screenshots and its log under --out."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
import time

sys.dont_write_bytecode = True

from prove_x11 import load_factor, say

TESTS = Path(__file__).resolve().parent
# What prove_x11.py checks without an option, and with each. `--perf` is a budget for a machine that does nothing else.
MODES = ("", "drawer", "ssh", "connect", "answer", "switcher", "find-inspect", "walkthrough", "go-to", "edit", "notes",
         "note-link-keys", "multiselect", "draw-tools", "images", "code", "notes-only", "changes-only", "browser-only",
         "terminal", "terminal-regressions")
CHROME = "google-chrome|google-chrome-stable|chromium|chromium-browser"
# The programs that a proof needs past those that all of them do; `|` is between ones of which either will do.
NEEDS = {"x11:find-inspect": ["xdpyinfo"], "browser_host": ["bun", CHROME, "dbus-daemon"], "call_graphs": ["rust-analyzer"],
         "client_link": ["bun"], "code_nav": ["rust-analyzer"], "draws_on": ["bun", CHROME], "host_ports": [CHROME, "sshd"], "install": ["bun", "readelf"],
         "live_web": [CHROME],
         "scroll": [CHROME], "m13": ["xinput"], "notifications": ["dbus-daemon"], "pictures": ["bun", CHROME],
         "point_at": [CHROME]}
COMMON = ("Xvfb", "xauth", "xdotool", "setxkbmap", "ffmpeg", "xclip", "tesseract", "git")
# No proof takes this long on a machine that has time for it.
LIMIT_S = 600


def missing(programs):
    return [names.replace("|", " or ") for names in programs if not any(map(shutil.which, names.split("|")))]


def proofs():
    """Each proof's command, by its name."""
    found = {f"x11:{mode}" if mode else "x11": [TESTS / "prove_x11.py", *([f"--{mode}"] if mode else [])]
             for mode in MODES}
    for path in sorted(TESTS.glob("prove_*_x11.py")):
        if path.name not in ("prove_x11.py", Path(__file__).name):
            found[path.name.removeprefix("prove_").removesuffix("_x11.py")] = [path]
    return found


def stop(proc):
    """End a proof as Ctrl+C does, so that it stops its own programs, and all that is left of it if it does not."""
    for number, patience in ((signal.SIGINT, 60), (signal.SIGKILL, None)):
        try:
            os.killpg(proc.pid, number)
        except ProcessLookupError:
            return
        try:
            proc.wait(patience)
            return
        except subprocess.TimeoutExpired:
            pass


def main():
    every = proofs()
    parser = argparse.ArgumentParser(description=__doc__, epilog=f"The names: {', '.join(every)}.")
    for name, text in (("viewer", "the built easl-desktop"), ("easld", "the host"), ("zmx", "runs the terminals"),
                       ("out", "a new directory for what the proofs save")):
        parser.add_argument(f"--{name}", required=True, type=Path, help=text)
    parser.add_argument("--scratch-parent", type=Path, default=Path("/tmp"), help="holds the private homes (default: /tmp)")
    parser.add_argument("--jobs", type=int, default=3, help="how many run at once (default: 3)")
    parser.add_argument("names", nargs="*", metavar="NAME", help="only these proofs")
    args = parser.parse_args()
    if unknown := set(args.names) - every.keys():
        parser.error(f"no such proof: {', '.join(sorted(unknown))}")
    if absent := missing(COMMON):
        parser.error(f"every proof needs {', '.join(absent)}")
    for name in ("viewer", "easld", "zmx"):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    args.out = args.out.absolute()
    args.out.mkdir(parents=True)
    running, results, stopped = set(), [], threading.Event()

    def run(name):
        if stopped.is_set():
            return
        if absent := missing(NEEDS.get(name, ())):
            results.append("SKIP")
            say(f"SKIP {name}: this machine has no {', '.join(absent)}")
            return
        failed, took, lines = attempt(name, args.out / name.replace(":", "-"))
        first = ""
        if failed and not stopped.is_set() and load_factor() >= 2:
            # Some steps are over before a machine with twice the work it has room for gets to look at them.
            first = f" at the second try, the first stopped at: {failed}"
            failed, took, lines = attempt(name, args.out / f"{name.replace(':', '-')}-again")
        if stopped.is_set():
            return
        results.append("FAIL" if failed else "PASS")
        say(f"FAIL {name} ({took}): {failed}" if failed else f"PASS {name} ({took}){first}")
        for line in () if failed else lines:
            if line.startswith("SKIP "):
                results.append("SKIP")
                say(f"SKIP {name}, a part: {line.removeprefix('SKIP ')}")

    def attempt(name, out):
        """What a run of a proof stopped at, or "", how long it took, and all that it said."""
        command, options = [sys.executable, *map(str, every[name])], every[name][0].read_text()
        for option, value in (("viewer", args.viewer), ("easld", args.easld), ("zmx", args.zmx), ("out", out),
                              ("scratch-parent", args.scratch_parent)):
            if f'"{option}"' in options or f'"--{option}"' in options:
                command += [f"--{option}", str(value)]
        log, began = out.with_suffix(".log"), time.monotonic()
        with log.open("wb") as output:
            proc = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=output, stderr=output,
                                    start_new_session=True)
            running.add(proc)
            # The limit grows with what else the machine does, for as long as it does it.
            left = LIMIT_S
            while proc.poll() is None and left > 0:
                try:
                    proc.wait(1)
                except subprocess.TimeoutExpired:
                    left -= 1 / load_factor()
            late = proc.poll() is None
            if late:
                stop(proc)
            running.discard(proc)
        lines = [line for line in log.read_text(errors="replace").splitlines() if line.strip()] or ["said nothing"]
        failed = f"{'took too long, after: ' if late else ''}{lines[-1].strip()[:300]}" if late or proc.returncode else ""
        return failed, f"{time.monotonic() - began:.0f} s", lines

    with ThreadPoolExecutor(args.jobs) as pool:
        try:
            for done in [pool.submit(run, name) for name in args.names or every]:
                done.result()
        except BaseException:
            stopped.set()
            for proc in list(running):
                stop(proc)
            raise
    say(", ".join(f"{results.count(word)} {text}" for word, text in (("PASS", "passed"), ("FAIL", "failed"),
                                                                     ("SKIP", "skipped"))))
    return "FAIL" in results


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
