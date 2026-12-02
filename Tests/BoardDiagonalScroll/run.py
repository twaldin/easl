#!/usr/bin/env python3
import json
import os
from pathlib import Path
import socket
import subprocess
import time


ROOT = Path(__file__).resolve().parents[2]


def dev(*args):
    return subprocess.check_output([ROOT / 'scripts/dev.sh', *args], cwd=ROOT, timeout=10)


def viewport(home):
    with socket.socket(socket.AF_UNIX) as channel:
        channel.settimeout(5)
        channel.connect(str(home / 'easl.sock'))
        channel.sendall(b'{"id":1,"method":"view.get","params":{}}\n')
        with channel.makefile('rb') as stream:
            reply = json.loads(stream.readline())
    if 'result' in reply:
        return reply['result']['viewport']
    error = reply['error']
    if error['code'] not in ('not_found', 'unavailable'):
        raise RuntimeError(error)


def wait_for(get, matches):
    deadline = time.monotonic() + 10
    while True:
        value = get()
        if matches(value):
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(f'Unexpected result: {value!r}')
        time.sleep(0.05)


def main():
    home = Path(os.environ['EASL_DEV_HOME'])
    log = home / 'app.log'

    def settled():
        # The board keeps moving for about half a second after the last replayed step.
        last = viewport(home)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            time.sleep(0.3)
            now = viewport(home)
            if now == last:
                return now
            last = now
        raise AssertionError(f'The board never stopped moving: {last!r}')

    def gesture(point, dx, dy):
        before = settled()
        with log.open('rb') as stream:
            stream.seek(0, os.SEEK_END)
            dev('input', 'scroll', *point, str(dx), str(dy), '--repeat', '20', '--gesture')
            receipt = b'DevInput: burst of 20 scroll took'
            wait_for(stream.readline, lambda line: receipt in line)
        after = settled()
        return (round(after['rect']['x'] - before['rect']['x'], 1), round(after['rect']['y'] - before['rect']['y'], 1))

    view = wait_for(lambda: viewport(home), lambda view: view and view['rect']['w'] > 0)
    point = (str(view['rect']['w'] / 2), str(view['rect']['h'] / 2))
    toggle = ('input', 'mainmenu', 'View/Allow Diagonal Board Scrolling')

    dx, dy = gesture(point, 20, 10)
    assert dx != 0 and dy == 0, f'Without the option, a diagonal trackpad pan should follow its dominant axis only: moved {dx}, {dy}'
    print(f'PASS never set, a diagonal pan moved only sideways: {dx}, {dy}')

    dev(*toggle)
    dx, dy = gesture(point, 20, 10)
    assert dy != 0 and 1.5 <= abs(dx / dy) <= 3, f'With the option on, the pan should follow both axes, about 2:1: moved {dx}, {dy}'
    print(f'PASS enabled, a diagonal pan moved along both axes: {dx}, {dy}')

    dev(*toggle)
    dx, dy = gesture(point, 20, 10)
    assert dx != 0 and dy == 0, f'Turned off again, the pan should follow its dominant axis only: moved {dx}, {dy}'
    print(f'PASS disabled again, a diagonal pan moved only sideways: {dx}, {dy}')


if __name__ == '__main__':
    main()
