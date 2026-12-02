import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import time


def capture(command, directory, *, cwd, env=None, timeout=120, sample_on_timeout=False):
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "command.json").write_text(json.dumps(command) + "\n")
    started = time.monotonic_ns()
    deadline = started + timeout * 1_000_000_000
    with (directory / "stdout.log").open("w") as stdout, (directory / "stderr.log").open("w") as stderr:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stdout, stderr=stderr,
                                   start_new_session=True)
        receipt = {"pid": process.pid, "start_ns": started, "spawn_ns": time.monotonic_ns(),
                   "deadline_ns": deadline, "timeout_seconds": timeout}
        (directory / "process.json").write_text(json.dumps(receipt) + "\n")
        print(f"{directory.name} spawned: {json.dumps(receipt)}", flush=True)
        try:
            process.wait(timeout=max(0, (deadline - time.monotonic_ns()) / 1_000_000_000))
            receipt["timed_out"] = False
        except subprocess.TimeoutExpired:
            receipt.update(timed_out=True, timeout_ns=time.monotonic_ns())
            try:
                if sample_on_timeout and process.poll() is None:
                    sample = ["/usr/bin/sample", str(process.pid), "3", "-file", str(directory / "sample.txt")]
                    receipt.update(sample_command=sample, sample_start_ns=time.monotonic_ns())
                    with (directory / "sample.log").open("w") as log:
                        try:
                            receipt["sample_exit"] = subprocess.run(sample, stdout=log, stderr=log, timeout=12).returncode
                        except (OSError, subprocess.TimeoutExpired) as error:
                            receipt["sample_error"] = str(error)
                    receipt["sample_end_ns"] = time.monotonic_ns()
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
        receipt.update(returncode=process.returncode, exit_ns=time.monotonic_ns())
    (directory / "result.json").write_text(json.dumps(receipt) + "\n")
    print(f"{directory.name} exited: {json.dumps(receipt)}", flush=True)
    return receipt


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("timeout", type=int)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    result = capture(args.command, args.directory, cwd=Path.cwd(), timeout=args.timeout)
    if args.directory.name in ("routing", "legacy-poll"):
        for stream in ("stdout", "stderr"):
            print((args.directory / f"{stream}.log").read_text(errors="replace"), end="")
    raise SystemExit(124 if result["timed_out"] else result["returncode"])
