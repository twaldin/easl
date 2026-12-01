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

    def zoom_in():
        with log.open('rb') as stream:
            stream.seek(0, os.SEEK_END)
            dev('input', 'shortcut', '=', '--mods', 'cmd', '--repeat', '9')
            wait_for(stream.readline, lambda line: b'DevInput: burst of 9 shortcut took' in line)
        return viewport(home)

    before = wait_for(lambda: viewport(home), lambda view: view and view['zoom'] == 1 and view['rect']['w'] > 0)
    after = zoom_in()
    assert after == before, f'Without the option, zoom in moved the board: {before} -> {after}'
    print(f'PASS never set, nine Command-= presses: {after}')

    toggle = ('input', 'mainmenu', 'View/Allow Board Zoom Past 100%')
    dev(*toggle)
    after = zoom_in()
    assert after['zoom'] == 4, f'With the option on, zoom in stopped at {after}'
    print(f'PASS enabled, nine Command-= presses: {after}')
    dev(*toggle)
    after = wait_for(lambda: viewport(home), lambda view: view and view['zoom'] == 1)
    print(f'PASS disabled without another zoom gesture: {after}')


if __name__ == '__main__':
    main()
