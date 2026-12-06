import collections
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import time

from PIL import ImageGrab

app, daemon, zmx, evidence = map(Path, sys.argv[1:5])
scratch = Path.cwd()
host = scratch / "host"
sock = scratch / "api.sock"
fixture = Path(__file__).with_name("workload.py").resolve()
engines = sys.argv[5:]
seen = collections.Counter()
rows = []
transcripts = {}


def stop_on_term(signum, _):
    raise SystemExit(128 + signum)


signal.signal(signal.SIGTERM, stop_on_term)


def until(label, check, seconds=8):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if value := check():
            return value
        time.sleep(0.025)
    raise AssertionError(label)


@contextlib.contextmanager
def running(argv, log, **kwargs):
    with log.open("wb") as f, subprocess.Popen(argv, stdout=f, stderr=subprocess.STDOUT, **kwargs) as proc:
        print("START", proc.pid, *argv, flush=True)
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)


def rpc(method, **params):
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(20)
        conn.connect(str(sock))
        conn.sendall(json.dumps(dict(id=1, method=method, params=params)).encode() + b"\n")
        with conn.makefile("rb") as reader:
            reply = json.loads(reader.readline())
    assert reply["ok"], (method, reply)
    return reply["result"]


def x(*args, check=True):
    return subprocess.run(["xdotool", *args], capture_output=True, check=check, text=True, timeout=3).stdout.strip()


def key(*names):
    x("key", "--clearmodifiers", "--delay", "0", *names)


def readlog(path):
    return path.read_text(errors="replace") if path.exists() else ""


def snap(log, predicate):
    n = readlog(log).count("\nEND\n")
    sent = 0.

    def find():
        nonlocal sent
        text = readlog(log)
        assert "FAULT " not in text, text[-1000:]
        dumps = re.findall(r"^DUMP .*?^END$", text, re.M | re.S)
        if match := next((dump for dump in dumps[n:] if predicate(dump)), None):
            return match
        if time.monotonic() - sent >= 0.15:
            key("F9")
            sent = time.monotonic()
    return until(f"matching grid dump in {log.name}", find)


def cell(tag):
    return lambda dump: re.search(rf"^CELL \d+ \d+ [0-9a-f]+ {re.escape(tag)}(?:$| )", dump, re.M)


def window_rect(wid):
    text = subprocess.check_output(["xwininfo", "-id", wid], text=True, timeout=3)
    get = lambda field: int(re.search(rf"{field}:\s+(-?\d+)", text).group(1))
    x0, y0 = get("Absolute upper-left X"), get("Absolute upper-left Y")
    return x0, y0, x0 + get("Width"), y0 + get("Height")


def capture(wid, path, zoom=None, cols=72):
    time.sleep(0.08)
    image = ImageGrab.grab(bbox=window_rect(wid)).convert("RGB")
    image.save(path)
    if zoom is not None:
        color = lambda x, y: image.getpixel((x, y))
        board, tile, viewport = (16, 24, 32), (21, 38, 50), (35, 54, 67)
        right = min(680, round(100 + (cols - 1.5) * zoom / 10))
        got = [color(x, 105) for x in (99, 100, right - 2, right + 1, 681)]
        assert got == [board, tile, tile, board if right == 680 else viewport, board], (path, right, got)
        print("PIXELS", path.name, "right", right, got)


def process_start(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    assert fields[0] not in ("Z", "X"), (pid, fields[0])
    return fields[19]


def memory(pid):
    status = Path(f"/proc/{pid}/status").read_text()
    return {k: int(re.search(rf"^{k}:\s+(\d+)", status, re.M).group(1)) for k in ("VmRSS", "VmHWM")}


def threads(pid):
    result = {}
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            name, rest = (task / "stat").read_text().rsplit(")", 1)
        except FileNotFoundError:
            continue
        fields = rest.split()
        result[task.name] = (name.split("(", 1)[1], int(fields[11]) + int(fields[12]))
    return result


@contextlib.contextmanager
def view(engine, log, session, expected, small=False):
    assert session()["labels"] == expected and session()["clients"] == 0
    env = dict(os.environ, ZMX_DIR=str(host / "zmx"), SHELL="/bin/false", TERM="xterm-256color", ZMX_TRACK_ENV="")
    with running([app, engine, *(["--small"] if small else []), zmx, "attach", session()["session"]], log, env=env) as proc:
        def window():
            assert proc.poll() is None, readlog(log)
            return x("search", "--onlyvisible", "--name", "^Easl terminal spike$", check=False)
        wid = until("visible native GPUI window", window)
        x("windowfocus", wid)
        until("exactly one zmx client", lambda: session()["clients"] == 1)
        assert "libvulkan_lvp.so" in Path(f"/proc/{proc.pid}/maps").read_text(), "lavapipe not mapped"
        yield proc, wid


def detach(proc, session, log):
    key("F12")
    assert proc.wait(timeout=5) == 0, readlog(log)
    assert "PTY_CLOSED requested=true" in readlog(log) and "FAULT " not in readlog(log), readlog(log)[-400:]
    until("no view attachment", lambda: session()["clients"] == 0)


def pass_arm(dp, engine):
    assert shutil.disk_usage(scratch).free >= 40 * 1024**3, "stop: 40 GiB disk floor"
    seen[engine] += 1
    arm = seen[engine]
    tag = f"{engine}-{arm}"
    root = scratch / tag
    root.mkdir()
    capture_run = arm == 1
    events = root / "workload.events"
    board = rpc("board.open", root=str(root))["board"]
    tile = rpc("object.create", board=board, type="terminal", props=dict(command=[sys.executable, str(fixture)]))["object"]["id"]
    labels = {f"canvas.{key}": value for key, value in dict(
        home=re.sub(r"[^A-Za-z0-9._-]", "_", str(host)), board=board, tile=tile).items()}
    def session():
        return next((s for s in rpc("session.list")["sessions"] if s["tile"] == tile), {})
    try:
        existing = until("owned session", session)
        assert existing["labels"] == labels and existing["clients"] == 0, existing
        zpid = existing["pid"]
        until("synthetic PTY child started", lambda: (root / "ready").exists())
        pid = int(re.search(r"^PID (\d+)$", readlog(events), re.M).group(1))
        identity = (process_start(pid), process_start(zpid))
        log = evidence / f"{tag}.log"
        with view(engine, log, session, labels) as (proc, wid):
            key("i")
            until("fixture initialized at 72x24", lambda: "INIT 72x24" in readlog(events))
            ready = snap(log, cell("READY"))
            assert "alt=false paste=true" in ready and cell("PRIMARY_KEEP")(ready), ready
            unicode = [(3, "U|"), (5, "界"), (7, "|"), (8, "e\u0301"), (9, "|Z")]
            for col, text in unicode:
                assert re.search(rf"^CELL \d+ {col} 75ddad {re.escape(text)}$", ready, re.M), ready
            if capture_run:
                capture(wid, evidence / f"{tag}-unicode.png", 100)
            key("a")
            alternate = snap(log, cell("ALT_ONLY"))
            assert "alt=true" in alternate and not cell("PRIMARY_KEEP")(alternate), alternate
            if capture_run:
                capture(wid, evidence / f"{tag}-alternate.png")
            key("a")
            restored = snap(log, cell("PRIMARY_KEEP"))
            assert "alt=false" in restored and not cell("ALT_ONLY")(restored), restored
            x("type", "--clearmodifiers", "--delay", "0", "TILE")
            key("Return")
            snap(log, cell("TYPED:TILE"))
            assert "TYPED 54494c45" in readlog(events)
            key("F8", "ctrl+shift+v")
            snap(log, cell("PASTE_OK:paste"))
            assert "PASTE " + "paste 界 e\u0301".encode().hex() in readlog(events)
            if capture_run:
                capture(wid, evidence / f"{tag}-typing-paste.png")
            x("mousemove", "--window", wid, "250", "260")
            x("click", "--repeat", "15", "--delay", "0", "4")
            history = snap(log, lambda d: re.search(r"HISTORY:0[0-4]\d", d) and not cell("READY")(d))
            assert "alt=false" in history
            if capture_run:
                capture(wid, evidence / f"{tag}-history.png")
            x("click", "--repeat", "15", "--delay", "0", "5")
            snap(log, lambda d: re.search(r"^CELL 4 3 [0-9a-f]+ READY$", d, re.M))
            profile = os.environ.get("EASL_SPIKE_PROFILE") == "1"
            if profile:
                ticks_before = threads(proc.pid)
                profile_start = time.monotonic()
            for index, zoom in enumerate((100, 50, 10), 1):
                key(f"F{index}")
                snap(log, lambda d: d.startswith(f"DUMP {zoom} 72x24"))
                for j in range(1, 9):
                    marker = f"FRAME:{(index-1)*8+j:04}"
                    key("b")
                    match = until(f"one rendered sample for {marker}", lambda: re.search(
                        rf"^SAMPLE {marker} {zoom} (\d+) (\d+) (\d+) (\d+) (\d+) (\d+)$", readlog(log), re.M))
                    metrics = list(map(int, match.groups()))
                    assert metrics[2] > 0, match.group()
                    rows.append(dict(engine=engine, run=arm, zoom=zoom, marker=marker,
                                     parse_us=metrics[0], snapshot_us=metrics[1], paint_us=metrics[2],
                                     key_to_read_us=metrics[3], read_to_paint_us=metrics[4], key_to_paint_us=metrics[5]))
                snap(log, lambda d: d.startswith(f"DUMP {zoom} 72x24")
                     and f"FRAME:{index*8:04}" in d and cell(f"TAIL:{index*8:04}")(d))
                if capture_run:
                    capture(wid, evidence / f"{tag}-zoom-{zoom}.png", zoom)
            if profile:
                ticks = collections.Counter()
                for tid, (name, total) in threads(proc.pid).items():
                    ticks[name] += total - ticks_before.get(tid, ("", 0))[1]
                print("CPU_PROFILE", tag, "seconds", round(time.monotonic() - profile_start, 3),
                      "clock_Hz", os.sysconf("SC_CLK_TCK"), ticks.most_common())
            print("RSS_KiB", tag, {key: memory(p) for key, p in dict(view=proc.pid, fixture=pid, zmx=zpid, easld=dp).items()})
            key("F1", "F4")
            snap(log, cell("WINCH:60x18"))
            assert "SIGWINCH 60x18" in readlog(events)
            key("d")
            snap(log, cell("DETACH_ARMED"))
            detach(proc, session, log)
        assert (process_start(pid), process_start(zpid)) == identity
        (root / "detached").touch()
        until("new fixture output with no viewer", lambda: "OUTPUT_WHILE_DETACHED" in readlog(events))
        assert session()["clients"] == 0
        log = evidence / f"{tag}-reattach.log"
        with view(engine, log, session, labels, small=True) as (proc, wid):
            replayed = snap(log, cell("DETACHED_OUTPUT"))
            assert "alt=false paste=true" in replayed and cell("DETACH_ARMED")(replayed), replayed
            key("r")
            resumed = snap(log, cell("RESUMED"))
            assert resumed.startswith("DUMP 100 60x18"), resumed
            if capture_run:
                capture(wid, evidence / f"{tag}-reattach.png", 100, cols=60)
            detach(proc, session, log)
        assert session()["pid"] == zpid and (process_start(pid), process_start(zpid)) == identity
        print("PASS", tag, "board", board, "tile", tile, "fixture_pid", pid, "zmx_pid", zpid, "proc_start_ticks", identity)
    finally:
        for name in ("workload.vt", "workload.events"):
            if (root / name).exists():
                shutil.copyfile(root / name, evidence / f"{tag}-{name}")
        rpc("object.delete", id=tile)
        until("only scratch session deleted", lambda: not session())
    transcript = (root / "workload.vt").read_bytes()
    print("VT_SHA256", tag, len(transcript), hashlib.sha256(transcript).hexdigest())
    transcripts[tag] = transcript


assert os.environ.get("DISPLAY", "").startswith(":")
assert Path(os.environ["XAUTHORITY"]).resolve() == scratch / "runtime" / "Xauthority"
assert not os.environ.get("EASL_SOCKET") and not os.environ.get("WAYLAND_DISPLAY")
with running([daemon, "--home", host, "--socket", sock, "--zmx", zmx, "--own-terminals"], evidence / "easld.log") as proc:
    until("scratch easld listened", sock.is_socket)
    for engine in engines:
        pass_arm(proc.pid, engine)
    assert rpc("session.list")["sessions"] == [], "scratch zmx namespace not empty"
assert len(set(transcripts.values())) == 1, "different fixture VT output across arms"
(evidence / "samples.json").write_text(json.dumps(rows, indent=2) + "\n")
for engine in seen:
    for zoom in (100, 50, 10):
        group = [row for row in rows if row["engine"] == engine and row["zoom"] == zoom]
        columns = list(group[0])[4:]
        print("MEDIAN_MIN_MAX_US", engine, zoom, len(group), {
            col: (statistics.median(values), min(values), max(values))
            for col in columns if (values := [row[col] for row in group])
        })
