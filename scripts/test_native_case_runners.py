import contextlib
import importlib.util
import io
import json
import os
from itertools import count, product
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


def load_runner(suite):
    source = Path(__file__).resolve().parents[1] / "Tests" / suite / "run.py"
    spec = importlib.util.spec_from_file_location(f"{suite}_runner", source)
    runner = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(runner)
    return runner


RUNNERS = [load_runner(suite) for suite in ("SelectionTyping", "TileScrolling")]
import native_case


class NativeCaseRunnerTests(unittest.TestCase):
    def test_consecutive_timeouts_stop_after_cleanup_and_non_timeouts_reset_the_streak(self):
        patterns = (
            (["pass"] + ["timeout"] * 3 + ["pass"] * 2, 4, "case-1"),
            (["timeout", "timeout", "fail"] + ["timeout"] * 3 + ["pass"] * 2, 6, "case-3"),
            (["timeout", "timeout", "pass"] + ["timeout"] * 3 + ["pass"] * 2, 6, "case-3"),
            (["timeout", "timeout", "pass", "timeout", "timeout", "fail", "timeout", "timeout"], 8, None),
            (["pass"] * 6, 6, None),
        )
        for runner, (outcomes, stopped_after, first_timeout) in product(RUNNERS, patterns):
            with self.subTest(runner=runner.__name__, outcomes=outcomes), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                build = root / "build"
                output = root / "output"
                source = root / "harness.swift"
                source.write_text("synthetic harness input\n")
                (root / "schema").mkdir()
                (root / "schema/easl-api.json").write_text("{}")
                objects = []
                for module in ("CanvasApp.build", "CanvasCore.build"):
                    obj = build / module / "fixture.o"
                    obj.parent.mkdir(parents=True)
                    obj.write_bytes(b"synthetic object")
                    objects.append(str(obj))
                (build / "Easl.product").mkdir()
                (build / "Easl.product/Objects.LinkFileList").write_text("\n".join(objects))
                (build / "description.json").write_text(json.dumps({
                    "swiftCommands": {"app": {"moduleName": "CanvasApp", "otherArguments": []}},
                }))
                (build / "Easl").write_bytes(b"synthetic binary")
                cases = [{"name": f"case-{index}", "baseline": "fixture"} for index in range(len(outcomes))]
                homes = []
                pids = count(12345)

                def popen(command, *, cwd, env, stdout, stderr):
                    outcome = "pass"
                    if command[0] == "fixture-swiftc":
                        (output / "SelectionTyping").write_bytes(b"synthetic executable")
                    elif command[-1] == "--list":
                        stdout.write(json.dumps(cases))
                    elif command[-1] == "stop":
                        stdout.write("fixture cleanup complete\n")
                    else:
                        name = command[-1]
                        outcome = outcomes[int(name.split("-")[1])]
                        home = Path(env["EASL_HOME"])
                        homes.append(home)
                        (home / "sessions.json").write_text(json.dumps({"case": name}))
                        (home / "board").mkdir()
                        (home / "board/input-fixture.bin").write_bytes(name.encode())
                        stdout.write(f"PASS {name}\n" if outcome == "pass" else f"started {name}\n")
                        stderr.write(f"diagnostic {name}\n")

                    def wait(timeout=None):
                        if outcome == "timeout" and timeout is not None:
                            raise subprocess.TimeoutExpired(command, timeout)
                        return 0 if outcome == "pass" else 1

                    return SimpleNamespace(pid=next(pids), wait=wait, kill=lambda: None, terminate=lambda: None)

                argv = [runner.__file__, "--bin-path", str(build), "--output", str(output),
                        "--resources", str(root), "--harness-source", str(source)]
                expected_exit = self.assertRaises(SystemExit) if "timeout" in outcomes else contextlib.nullcontext()
                with patch.object(sys, "argv", argv), \
                        patch.object(runner.platform, "system", return_value="Darwin"), \
                        patch.object(runner.subprocess, "check_output", side_effect=["fixture-swiftc", "/fixture-sdk"]), \
                        patch.object(runner.subprocess, "Popen", side_effect=popen), \
                        patch.object(native_case, "sample_timeout", side_effect=lambda child, _: {
                            "pid": child.pid, "status": "sampler-failed"}), \
                        patch.dict(os.environ, {"HOME": str(root)}), \
                        contextlib.redirect_stdout(io.StringIO()), \
                        expected_exit as raised:
                    runner.main()

                message = str(raised.exception) if raised else ""
                results = json.loads((output / "results.json").read_text())
                self.assertEqual([result["name"] for result in results], [case["name"] for case in cases[:stopped_after]])
                first_sample = [cases[outcomes.index("timeout")]["name"]] if "timeout" in outcomes else []
                self.assertEqual([result["name"] for result in results if "timeout_sample" in result], first_sample)
                for name in first_sample:
                    case_dir = output / name
                    pid = json.loads((case_dir / "process.json").read_text())["pid"]
                    self.assertEqual(json.loads((case_dir / "result.json").read_text())["timeout_sample"],
                                     {"pid": pid, "status": "sampler-failed"})
                self.assertTrue(all(not home.exists() for home in homes))
                for case, outcome, result in zip(cases, outcomes, results):
                    directory = output / case["name"]
                    self.assertEqual(result["timed_out"], outcome == "timeout")
                    self.assertEqual(result["passed"], outcome == "pass")
                    self.assertEqual(result["cleanup"]["returncode"], 0)
                    self.assertEqual(json.loads((directory / "result.json").read_text())["timed_out"], outcome == "timeout")
                    self.assertEqual(json.loads((directory / "sessions.json").read_text()), {"case": case["name"]})
                    self.assertEqual((directory / "input-fixture.bin").read_bytes(), case["name"].encode())
                    self.assertEqual((directory / "cleanup/stdout.log").read_text(), "fixture cleanup complete\n")
                    self.assertIn(case["name"], (directory / "stdout.log").read_text())
                    self.assertIn(case["name"], (directory / "stderr.log").read_text())
                if first_timeout is not None:
                    self.assertIn(first_timeout, message)
                    self.assertIn("3 consecutive case timeouts", message)
                    self.assertEqual(json.loads((output / "aborted.json").read_text()), {
                        "first_timed_out_case": first_timeout,
                        "not_run_cases": cases[stopped_after:],
                    })
                    for case in cases[stopped_after:]:
                        self.assertFalse((output / case["name"]).exists())
                else:
                    if "timeout" in outcomes:
                        self.assertIn("Selection/typing failures:", message)
                    self.assertFalse((output / "aborted.json").exists())

    def test_unavailable_sampler_keeps_timeout_red_and_reaps_child(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            with patch.object(native_case, "SAMPLE", str(directory / "missing-sampler")):
                verdict = native_case.capture(["/bin/sleep", "10"], directory, cwd=directory, timeout=0.1,
                                              sample_on_timeout=True)
            self.assertTrue(verdict["timed_out"])
            self.assertIsNone(verdict["returncode"])
            self.assertEqual(json.loads((directory / "result.json").read_text()), verdict)
            pid = json.loads((directory / "process.json").read_text())["pid"]
            self.assertEqual(verdict["timeout_sample"]["pid"], pid)
            self.assertEqual(verdict["timeout_sample"]["status"], "sampler-unavailable")
            with self.assertRaises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)
            self.assertFalse((directory / "sample.txt").exists())

    def test_interrupt_during_sampling_keeps_timeout_receipt_and_reaps_child(self):
        def interrupt_sampling(child, _):
            self.addCleanup(child.wait)
            self.addCleanup(child.kill)
            raise KeyboardInterrupt

        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            with patch.object(native_case, "sample_timeout", side_effect=interrupt_sampling) as sample:
                try:
                    verdict = native_case.capture([sys.executable, "-c", "import signal; signal.pause()"],
                                                  directory, cwd=directory, timeout=0.1, sample_on_timeout=True)
                except KeyboardInterrupt:
                    self.fail("sampling interrupt escaped capture without a verdict")
            self.assertTrue(verdict["timed_out"])
            self.assertTrue(verdict["interrupted"])
            self.assertIsNone(verdict["returncode"])
            self.assertEqual(json.loads((directory / "result.json").read_text()), verdict)
            pid = json.loads((directory / "process.json").read_text())["pid"]
            sample.assert_called_once()
            self.assertEqual(sample.call_args.args[0].pid, pid)
            with self.assertRaises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)


if __name__ == "__main__":
    unittest.main()
