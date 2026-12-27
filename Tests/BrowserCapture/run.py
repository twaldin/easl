#!/usr/bin/env python3
import argparse
import json
import os
import pathlib
import platform
import shlex
import shutil
import subprocess
import tempfile


def compile(root, build, executable):
    link_file = build / "Easl.product" / "Objects.LinkFileList"
    if not link_file.is_file() or not (build / "description.json").is_file():
        raise SystemExit("Build Easl with --build-system native and testing enabled first. This runner never rebuilds the app.")
    objects = [pathlib.Path(p) for p in shlex.split(link_file.read_text())]
    missing = [str(p) for p in objects if not p.is_file()]
    if missing:
        raise SystemExit(f"Missing compiled objects: {missing}")
    compiler = subprocess.check_output(["xcrun", "--find", "swiftc"], text=True).strip()
    sdk = subprocess.check_output(["xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True).strip()
    command = [compiler, "-swift-version", "6", "-parse-as-library", "-enable-testing",
               "-sdk", sdk, "-target", f"{platform.machine()}-apple-macosx14.0",
               "-I", str(build / "Modules"), "-I", str(build)]
    description = json.loads((build / "description.json").read_text())
    app = next(value for value in description["swiftCommands"].values() if value["moduleName"] == "CanvasApp")
    arguments = app["otherArguments"]
    for index, argument in enumerate(arguments[:-1]):
        if argument == "-Xcc":
            command.extend(["-Xcc", arguments[index + 1]])
        elif argument == "-I" and "libghostty" in arguments[index + 1]:
            command.extend(["-I", arguments[index + 1]])
    command.append(str(root / "Tests/BrowserCapture/BrowserCapture.swift"))
    command.extend(str(p) for p in objects)
    command.extend(["-F", str(build), "-L", str(build), "-lghostty",
                    "-framework", "AppKit", "-framework", "QuartzCore", "-framework", "Carbon", "-lc++",
                    "-Xlinker", "-e", "-Xlinker", "_EaslBrowserCaptureMain", "-o", str(executable)])
    subprocess.run(command, cwd=root, check=True)


def main():
    parser = argparse.ArgumentParser(description="Check, or measure, how a streamed browser page is captured, against an existing Easl build.")
    parser.add_argument("--bin-path", required=True, type=pathlib.Path)
    parser.add_argument("--executable", type=pathlib.Path, help="Run this earlier link of the harness instead of linking it now.")
    parser.add_argument("--link-only", type=pathlib.Path, help="Link the harness to this path and stop.")
    parser.add_argument("--measure", type=int, default=0, metavar="N", help="Print costs and delays, N samples each, instead of checking.")
    parser.add_argument("--ack", type=int, default=0, metavar="MS", help="How long the JPEG viewer takes to acknowledge a frame; from 40 on it gets video.")
    parser.add_argument("--cases", default="", help="Measure only these, separated by commas.")
    args = parser.parse_args()
    if platform.system() != "Darwin":
        parser.error("This WebKit regression requires macOS.")
    root = pathlib.Path(__file__).resolve().parents[2]
    build = args.bin_path.resolve()
    if args.link_only:
        return compile(root, build, args.link_only.resolve())
    executable = args.executable.resolve() if args.executable else build / "BrowserCapture"
    if not args.executable:
        compile(root, build, executable)
    with tempfile.TemporaryDirectory(prefix="easl-capture-", dir="/tmp") as temporary:
        environment = os.environ.copy()
        environment["EASL_HOME"] = temporary
        environment["CFFIXED_USER_HOME"] = temporary
        environment["XDG_CONFIG_HOME"] = temporary
        environment["EASL_NO_ACTIVATE"] = "1"
        environment["EASL_CAPTURE_SAMPLES"] = str(args.measure)
        environment["EASL_CAPTURE_CASES"] = args.cases
        environment["EASL_CAPTURE_ACK"] = str(args.ack)
        environment.pop("EASL_ROOT", None)
        # WebKit reads files beside the page only.
        pages = pathlib.Path(temporary) / "pages"
        pages.mkdir()
        shutil.copy(root / "Tests/BrowserCapture/Fixtures/page.html", pages)
        shutil.copy(root / "Tests/VideoPlayback/Fixtures/h264-aac.mp4", pages / "video.mp4")
        subprocess.run([str(executable), str(pages)], cwd=root, env=environment,
                       check=True, timeout=3000 if args.measure else 120)


if __name__ == "__main__":
    main()
