"""Collect one explicitly chosen M1 series, or report from saved files only."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
from uuid import uuid4

from analysis import COUNTS, SIZES, load, require, summarize, validate
import windows_sample


def write(path, data):
    with path.open("x", encoding="utf-8") as file:
        json.dump(data, file, allow_nan=False)
        file.write("\n")


def launch(directory, args, boot):
    directory.mkdir()
    profile = directory / "profile"
    profile.mkdir()
    request = dict(id=str(uuid4()), mode=args.mode, expected=args.expected,
                   fixture=str(args.fixture))
    write(directory / "request.json", request)
    env = {key: value for key, value in os.environ.items() if not key.startswith("MDFILE_")}
    env.update(APPDATA=str(profile), LOCALAPPDATA=str(profile),
               MDFILE_M1_REQUEST=json.dumps(request))
    raw = dict(request, boot=boot, launched_ns=time.time_ns())
    deadline = time.monotonic() + 60
    try:
        with (directory / "log.txt").open("xb") as log:
            child = subprocess.Popen([str(args.exe), "--measure-m1", "--", str(args.fixture)],
                                     cwd=directory, env=env, stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=subprocess.STDOUT)
            try:
                raw["pid"] = child.pid
                if args.mode != "scroll":
                    raw.update(windows_sample.sample(child))
                raw["exit"] = child.wait(timeout=deadline - time.monotonic())
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=5)
        # Never hash the binary or enumerate the fixture before a cold launch.
        raw["exe_bytes"] = args.exe.stat().st_size
        with args.exe.open("rb") as file:
            raw["sha256"] = hashlib.file_digest(file, "sha256").hexdigest()
        raw["app"] = load(directory / "result.json")
        validate(raw, args.mode, args.expected)
    except Exception as error:
        write(directory / "rejected.json", dict(raw, reason=str(error)))
        raise
    write(directory / "accepted.json", raw)
    return raw


def records(series):
    return [load(path) for path in sorted(series.glob("run-*/accepted.json"))]


def collect(args, series):
    require(os.name == "nt", "collection requires Windows")
    for path in (args.fixture, args.exe, args.out):
        require(path.is_absolute() and len(path.drive) == 2 and ".." not in path.parts,
                "supply absolute local paths")
    require(not args.out.is_relative_to(args.fixture), "output inside fixture")
    require(args.exe.name.lower() == "mdfile.exe", "expected release mdfile.exe")
    boot = windows_sample.boot_id()
    cold = args.mode == "after-reboot"
    series.mkdir(parents=True, exist_ok=cold)
    if cold:
        previous = records(series)
        require(len(previous) < COUNTS[args.mode], "cold series already full")
        for record in previous:
            validate(record, args.mode, args.expected)
            require(record["fixture"] == str(args.fixture), "changed fixture")
        # Exclusive, shared across both sizes. Even a failed attempt warms the cache.
        write(args.out / f"boot-{boot}.json", dict(mode=args.mode, expected=args.expected))
        launch(series / f"run-{boot}", args, boot)
        print(f"Saved {len(previous) + 1}/5. Use report after the fifth reboot.")
    else:
        try:
            write(args.out / f"boot-{boot}.json", dict(mode=args.mode, expected=args.expected))
        except FileExistsError:
            pass
        launch(series / "warmup", args, boot)
        for index in range(1, COUNTS[args.mode] + 1):
            launch(series / f"run-{index:02}", args, boot)


def report(args, series):
    rows = records(series)
    if args.mode == "after-reboot":
        other_size, = set(SIZES) - {args.expected}
        other = args.out / f"after-reboot-{other_size}"
        used = {r["boot"] for r in records(other)}
        require(not any(r["boot"] in used for r in rows), "boot reused across sizes")
    print(json.dumps(summarize(rows, args.mode, args.expected), indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("collect", "report"):
        command = commands.add_parser(name)
        command.add_argument("mode", choices=COUNTS)
        command.add_argument("--expected", type=int, choices=SIZES, required=True)
        command.add_argument("--out", required=True, type=Path)
        if name == "collect":
            command.add_argument("--exe", required=True, type=Path)
            command.add_argument("--fixture", required=True, type=Path)
    args = parser.parse_args()
    series = args.out / f"{args.mode}-{args.expected}"
    try:
        require(args.mode != "scroll" or args.expected == 100000, "scroll needs 100k")
        if args.command == "collect":
            collect(args, series)
            if args.mode == "after-reboot":
                return
        report(args, series)
    except (OSError, ValueError, KeyError, IndexError, TypeError, OverflowError,
            RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{series}: {error}\n")


if __name__ == "__main__":
    main()
