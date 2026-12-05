import json
import subprocess
import time


SAMPLE = "/usr/bin/sample"


def sample_timeout(process, directory):
    receipt = {"pid": process.pid}
    if process.poll() is not None:
        return {**receipt, "status": "child-exited"}
    # No other waiter owns this child, so its PID cannot be reused before sampling ends.
    started = time.monotonic()
    try:
        with (directory / "sample.log").open("wb") as log:
            result = subprocess.run([SAMPLE, str(process.pid), "1", "1", "-file", str(directory / "sample.txt")],
                                    stdout=log, stderr=subprocess.STDOUT, timeout=5)
        receipt.update(status="sampled" if result.returncode == 0 else "sampler-failed",
                       returncode=result.returncode)
    except subprocess.TimeoutExpired:
        receipt["status"] = "sampler-timed-out"
    except OSError as error:
        receipt.update(status="sampler-unavailable", error=str(error))
    receipt["duration_seconds"] = time.monotonic() - started
    return receipt


def capture(command, directory, *, cwd, env=None, timeout=120, sample_on_timeout=False):
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "command.json").write_text(json.dumps(command, indent=2) + "\n")
    started = time.monotonic()
    with (directory / "stdout.log").open("w") as stdout, (directory / "stderr.log").open("w") as stderr:
        process = None
        try:
            process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stdout, stderr=stderr)
            (directory / "process.json").write_text(json.dumps({"pid": process.pid, "command": command}, indent=2) + "\n")
            verdict = {"returncode": process.wait(timeout=timeout), "timed_out": False}
        except subprocess.TimeoutExpired:
            verdict = {"returncode": None, "timed_out": True}
            try:
                if sample_on_timeout:
                    verdict["timeout_sample"] = sample_timeout(process, directory)
            except KeyboardInterrupt:
                verdict["interrupted"] = True
            finally:
                process.kill()
                process.wait()
        except KeyboardInterrupt:
            if process is not None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            verdict = {"returncode": None, "timed_out": False, "interrupted": True}
        except OSError as error:
            stderr.write(str(error) + "\n")
            verdict = {"returncode": None, "timed_out": False, "error": str(error)}
    verdict["duration_seconds"] = time.monotonic() - started
    (directory / "result.json").write_text(json.dumps(verdict, indent=2) + "\n")
    return verdict


class CaseTimeouts:
    def __init__(self):
        self.sample_next = True
        self.streak = []

    def check(self, results, cases, output, suite):
        result = results[-1]
        if result["timed_out"]:
            self.sample_next = False
            self.streak.append(result["name"])
        else:
            self.streak.clear()
        if len(self.streak) == 3:
            first = self.streak[0]
            (output / "aborted.json").write_text(json.dumps({
                "first_timed_out_case": first,
                "not_run_cases": cases[len(results):],
            }, indent=2) + "\n")
            raise SystemExit(f"{suite} runner hung at {first}: 3 consecutive case timeouts; remaining cases not run.")
