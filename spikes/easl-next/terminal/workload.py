import fcntl
import os
from pathlib import Path
import select
import signal
import struct
import termios
import tty

root = Path(os.environ["EASL_BOARD_ROOT"])
trace = (root / "workload.vt").open("wb", buffering=0)
events = (root / "workload.events").open("w", buffering=1)
geometry = (0, 0)
initialized = alt = detached = False
frame = 0


def emit(text):
    data = text.encode()
    trace.write(data)
    while data:
        data = data[os.write(1, data):]


def dimensions():
    rows, cols, _, _ = struct.unpack("HHHH", fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8)))
    return cols, rows


def resized(signum, _):
    global geometry
    new = dimensions()
    if geometry != new:
        geometry = new
        events.write(f"SIGWINCH {new[0]}x{new[1]}\n")
        if initialized:
            emit(f"\r\n   WINCH:{new[0]}x{new[1]}\x1b[K")


def command(key):
    global alt, initialized, frame
    if key == b"i" and not initialized:
        initialized = True
        cols, rows = dimensions()
        events.write(f"INIT {cols}x{rows}\n")
        emit("\x1b[2J\x1b[H\x1b[?2004h" + "".join(
            f"   HISTORY:{i:03d} | fixed lines for scrollback\r\n" for i in range(80)
        ) + "\x1b[3;1H   PRIMARY_KEEP\x1b[K\r\n   \x1b[38;2;117;221;173mU|界|e\u0301|Z\x1b[0m\x1b[K\r\n   READY\x1b[K")
    elif key == b"a":
        alt = not alt
        emit("\x1b[?1049h\x1b[2J\x1b[H   ALT_ONLY" if alt else "\x1b[?1049l")
    elif key == b"b":
        frame += 1
        cols, rows = dimensions()
        fill = str(frame % 10) * (cols - 10)
        emit("\x1b[H" + "".join(
            f"   R{row:02}:{fill}\x1b[K\r\n" for row in range(1, rows)
        ) + f"   TAIL:{frame:04}\x1b[K\x1b[1;4HFRAME:{frame:04}")
    elif key == b"d":
        emit("\r\n   DETACH_ARMED\x1b[K")
    elif key == b"r":
        emit("\r\n   RESUMED\x1b[K")


tty.setraw(0)
signal.signal(signal.SIGWINCH, resized)
events.write(f"PID {os.getpid()}\n")
(root / "ready").touch()
line = bytearray()
buf = bytearray()
start, end = b"\x1b[200~", b"\x1b[201~"
while True:
    if not detached and (root / "detached").exists():
        detached = True
        emit("\r\n   DETACHED_OUTPUT\x1b[K")
        events.write("OUTPUT_WHILE_DETACHED\n")
    if not select.select([0], [], [], 0.04)[0]:
        continue
    data = os.read(0, 4096)
    if not data:
        break
    buf.extend(data)
    while buf:
        if buf[0] == 0x1b:
            if len(buf) < len(start) and start.startswith(buf):
                break
            if buf.startswith(start):
                stop = buf.find(end, len(start))
                if stop < 0:
                    break
                payload = bytes(buf[len(start):stop])
                del buf[:stop + len(end)]
                events.write(f"PASTE {payload.hex()}\n")
                emit("\r\n   PASTE_OK:" + payload.decode() + "\x1b[K")
                continue
        key = bytes(buf[:1])
        del buf[:1]
        if key in (b"i", b"a", b"b", b"d", b"r") and not line:
            command(key)
        elif key == b"\r":
            events.write(f"TYPED {line.hex()}\n")
            emit("\r\n   TYPED:" + line.decode(errors="replace") + "\x1b[K")
            line.clear()
        elif key == b"\x7f":
            del line[-1:]
        elif 32 <= key[0] <= 126:
            line.extend(key)
