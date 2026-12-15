"""Collect one explicitly chosen M1 series, or report from saved files only."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from uuid import UUID, uuid4, uuid5

from analysis import COUNTS, SIZES, load, require, summarize, validate
import windows_sample


def write(path, data, *, replace=False):
    text = json.dumps(data, allow_nan=False)
    # Collection is Windows-only: rename without replace fails on an existing destination.
    tmp = path.with_name(f".{path.name}-{uuid4()}.tmp")
    # Exclusive creation must succeed before cleanup owns this name.
    file = tmp.open("x", encoding="utf-8")
    published = False
    try:
        with file:
            file.write(text + "\n")
            file.flush()
            os.fsync(file.fileno())
        if replace:
            tmp.replace(path)
        else:
            tmp.rename(path)
        published = True
    finally:
        if not published:
            tmp.unlink(missing_ok=True)


def checked_directory(path, *, resume=False):
    """Validate the parent before mkdir and the leaf before any child writes."""
    windows_sample.check_local(path.parent)
    try:
        path.mkdir()
    except FileExistsError:
        if not resume:
            raise
    windows_sample.check_local(path)
    require(path.is_dir(), f"expected directory: {path}")


def image_info(image):
    return dict(exe_bytes=os.fstat(image.fileno()).st_size,
                sha256=hashlib.file_digest(image, "sha256").hexdigest())


def check_system_drive(path):
    system = Path(os.environ["SystemRoot"])
    require(system.is_absolute() and path.drive.lower() == system.drive.lower(),
            "empty-state profiles must be on the Windows system drive")


def prepare(args):
    require(os.name == "nt", "preparation requires Windows")
    if args.with_state:
        check_system_drive(args.out)
    devices = {}
    for path in (args.small, args.big, args.exe, args.out.parent):
        device = windows_sample.check_local(path, allow_root=path == args.out.parent)
        require(devices.setdefault(device, path.drive.lower()) == path.drive.lower(),
                "multiple drive aliases for one volume")
    require(args.out.name and not args.out.name.endswith((" ", ".")) and ":" not in args.out.name,
            "invalid output directory")
    require(args.exe.name.lower() == "mdfile.exe" and args.exe.is_file(), "expected mdfile.exe")
    require(args.small.name and args.big.name and args.small.is_dir() and args.big.is_dir(),
            "expected two non-root fixture directories")
    roots = (args.small, args.big, args.out)
    for i, root in enumerate(roots):
        for other in roots[i + 1:]:
            require(not root.is_relative_to(other) and not other.is_relative_to(root),
                    "overlapping fixtures or output")
        require(not args.exe.is_relative_to(root), "image inside fixture or output")
    with windows_sample.held_file(args.exe) as image:
        manifest = dict(campaign=str(uuid4()), state="disabled", out=str(args.out), exe=str(args.exe),
                        prepared_boot=windows_sample.boot_id(),
                        image_id=os.fstat(image.fileno()).st_ino,
                        fixtures={"1000": str(args.small), "100000": str(args.big)},
                        **image_info(image))
    if args.with_state:
        manifest["comparison"] = dict(campaign=str(uuid4()), state="empty")
    args.out.mkdir()
    windows_sample.check_local(args.out)
    write(args.out / "campaign.json", manifest)


def campaign(args):
    manifest = load(args.out / "campaign.json")
    require(manifest["out"] == str(args.out), "use exact prepared campaign path and case")
    require(manifest["state"] == "disabled", "wrong baseline state")
    if args.state == "empty":
        comparison = manifest.get("comparison", {})
        require(comparison.get("state") == "empty" and comparison["campaign"] != manifest["campaign"],
                "prepare with --with-state for a distinct empty-state comparison")
    args.exe = Path(manifest["exe"])
    args.fixture = Path(manifest["fixtures"][str(args.expected)])
    args.manifest = manifest


def series_path(args, expected):
    prefix = "empty-" if args.state == "empty" else ""
    return args.out / f"{prefix}{args.mode}-{expected}"


def request_for(args, boot, index):
    campaign_id = (args.manifest["comparison"] if args.state == "empty" else args.manifest)["campaign"]
    key = f"{args.mode}/{args.expected}/{boot}/{index}"
    return dict(id=str(uuid5(UUID(campaign_id), key)), campaign=campaign_id, state=args.state,
                mode=args.mode, expected=args.expected, fixture=str(args.fixture),
                boot=boot, index=index)


def child_diagnostic(directory, code):
    reason = f"child exit {code}"
    try:
        with (directory / "log.txt").open("rb") as log:
            lines = log.read(65536).splitlines()
            for prefix in (b"mdfile measurement:", b"mdfile: "):
                for line in lines:
                    if line.startswith(prefix):
                        return f"{reason}: {line[:2048].decode('utf-8', errors='replace').strip()}"
    except OSError:
        pass  # Never mask a known exit code with a secondary log failure.
    return reason


def launch(directory, args, boot, index):
    checked_directory(directory)
    profile = directory / "profile"
    checked_directory(profile)
    require(not any(profile.iterdir()), "profile must start empty")
    request = request_for(args, boot, index)
    write(directory / "request.json", request)
    env = {key: value for key, value in os.environ.items() if not key.startswith("MDFILE_")}
    env.update(APPDATA=str(profile), LOCALAPPDATA=str(profile), USERPROFILE=str(profile),
               MDFILE_SKIP_DISCOVERY="1", MDFILE_M1_REQUEST=json.dumps(request))
    raw = dict(request)
    try:
        with windows_sample.held_file(args.exe) as image, (directory / "log.txt").open("xb") as log:
            require(os.fstat(image.fileno()).st_ino == args.manifest["image_id"],
                    "replaced campaign executable")
            deadline = time.monotonic() + 60
            raw["launch_ft"] = windows_sample.filetime()
            child = subprocess.Popen([str(args.exe), "--measure-m1", "--", str(args.fixture)],
                                     cwd=directory, env=env, stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=subprocess.STDOUT)
            try:
                raw["returned_ft"] = windows_sample.filetime()
                raw["pid"] = child.pid
                if args.mode != "scroll":
                    raw.update(windows_sample.sample(child))
                raw["exit"] = child.wait(timeout=deadline - time.monotonic())
            finally:
                status = child.poll()
                if status is None:
                    child.kill()
                    child.wait(timeout=5)
                elif "exit" not in raw:
                    raw["early_exit"] = status
            # Same pinned handle, first content read only after the child exits.
            raw.update(image_info(image))
        check_image(raw, args.manifest)
        windows_sample.check_local(directory)
        if raw["exit"]:
            raise RuntimeError("measurement child failed")
        raw["app"] = load(directory / "result.json")
        validate(raw, args.mode, args.expected)
        write(directory / "accepted.json", raw)
    except Exception as error:
        windows_sample.check_local(directory)
        reason = ascii(error)
        failed_child = "early_exit" in raw or raw.get("exit")
        if failed_child:
            code = raw.get("early_exit", raw.get("exit"))
            reason = f"{child_diagnostic(directory, code)}; {reason}"
        write(directory / "rejected.json", dict(request, reason=reason))
        if failed_child:
            raise RuntimeError(reason) from error
        raise
    return raw


def check_image(raw, manifest):
    for key in ("exe_bytes", "sha256"):
        require(raw[key] == manifest[key], f"campaign image mismatch: {key}")


def marker(args, boot, index):
    require(str(UUID(boot)) == boot, "noncanonical boot")
    data = dict(campaign=args.manifest["campaign"], boot=boot)
    if args.mode == "after-reboot":
        require(boot != args.manifest["prepared_boot"], "reboot after prepare")
        data["cold"] = request_for(args, boot, index)
    return data


def settle(path, data, directory):
    """Only under collection.lock. The terminal marker never reverts to pending."""
    request = data["cold"]
    checked_directory(directory, resume=True)
    if not (directory / "request.json").exists():
        write(directory / "request.json", request)
    if (directory / "accepted.json").exists():
        state = "accepted"
    else:
        state = "rejected"
        if not (directory / "rejected.json").exists():
            write(directory / "rejected.json", dict(request, reason="interrupted collection"))
    write(path, dict(data, state=state), replace=True)
    return state


def cold_slots(args, series, recover):
    slots = []
    other_size, = set(SIZES) - {args.expected}
    other = series_path(args, other_size)
    for path in args.out.glob("boot-*.json"):
        data = load(path)
        if ("cold" not in data or data["cold"]["expected"] != args.expected
                or data["cold"]["state"] != args.state):
            continue
        boot = data["boot"]
        index = data["cold"]["index"]
        require(type(index) is int and 1 <= index <= COUNTS[args.mode], "invalid cold index")
        expected = marker(args, boot, index)
        state = data["state"]
        require(path.name == f"boot-{boot}.json" and data == dict(expected, state=state),
                "wrong cold marker")
        name = f"run-{boot}"
        require(not (other / name).exists(), "boot reused across sizes")
        directory = series / name
        if state == "pending" and recover:
            state = settle(path, data, directory)
            print(f"Recovered interrupted boot {boot} as {state}", file=sys.stderr)
        require(state in ("accepted", "rejected"), "pending boot: recover under collect")
        require((directory / f"{state}.json").is_file(), f"lost {state} record for {boot}")
        slots.append((index, name, boot))
    return slots


def records(args, series, *, recover=False, rejected=None):
    cold = args.mode == "after-reboot"
    if cold:
        slots = cold_slots(args, series, recover)
    else:
        boot = load(series / "warmup/request.json")["boot"]
        slots = [(0, "warmup", boot)] + [
            (i, f"run-{i:02}", boot) for i in range(1, COUNTS[args.mode] + 1)]
        require(load(args.out / f"boot-{UUID(boot)}.json") == marker(args, boot, 0),
                "wrong boot marker")
    require({p.name for p in series.iterdir()} == {name for _, name, _ in slots},
            "wrong run directories")

    rows = []
    for index, name, boot in sorted(slots):
        directory = series / name
        request = request_for(args, boot, index)
        require(load(directory / "request.json") == request, "wrong request")
        accepted = directory / "accepted.json"
        if (directory / "rejected.json").exists():
            rejection = load(directory / "rejected.json")
            reason = rejection.pop("reason")
            require(cold and not accepted.exists() and isinstance(reason, str) and reason
                    and rejection == request, "ambiguous or rejected run")
            if rejected is not None:
                rejected.append(dict(boot=boot, index=index, reason=reason))
            continue
        raw = load(accepted)
        require(all(raw[k] == v for k, v in request.items()), "wrong accepted identity")
        require(raw["app"] == load(directory / "result.json"), "wrong app result")
        check_image(raw, args.manifest)
        validate(raw, args.mode, args.expected)
        if index:
            require(index == len(rows) + 1, "missing or duplicate index")
            rows.append(raw)
    return rows


def collect(args, series):
    require(os.name == "nt", "collection requires Windows")
    if args.state == "empty":
        check_system_drive(args.out)
        require("MDFILE_NO_STATE" not in os.environ, "unset MDFILE_NO_STATE for comparison")
    windows_sample.check_local(args.out)
    with windows_sample.held_file(args.out / "collection.lock", lock=True):
        campaign(args)
        require(str(series) == str(series_path(args, args.expected)),
                "wrong campaign series spelling")
        windows_sample.check_local(args.exe)
        # Resolve only the drive mapping, never open the fixture before the child.
        windows_sample.fixed_device(args.fixture)
        collect_locked(args, series)


def collect_locked(args, series):
    boot = windows_sample.boot_id()
    cold = args.mode == "after-reboot"
    path = args.out / f"boot-{boot}.json"
    if cold:
        checked_directory(series, resume=True)
        previous = records(args, series, recover=True)
        require(len(previous) < COUNTS[args.mode], "cold series already full")
        index = len(previous) + 1
        # Exclusive, shared across both sizes. Even a failed attempt warms the cache.
        data = dict(marker(args, boot, index), state="pending")
        write(path, data)
        directory = series / f"run-{boot}"
        try:
            launch(directory, args, boot, index)
        finally:
            settle(path, data, directory)
        print(f"Saved {index}/5. Use report after the fifth reboot.")
    else:
        expected_marker = marker(args, boot, 0)
        reserved = path.exists()
        if reserved:
            require(load(path) == expected_marker, "wrong campaign or cold boot reserved")
        checked_directory(series)
        if not reserved:
            write(path, expected_marker)
        launch(series / "warmup", args, boot, 0)
        for index in range(1, COUNTS[args.mode] + 1):
            launch(series / f"run-{index:02}", args, boot, index)


def report(args, series):
    campaign(args)
    rejected = []
    rows = records(args, series, rejected=rejected)
    result = summarize(rows, args.mode, args.expected)
    if args.mode == "after-reboot":
        result.update(rejected_count=len(rejected), rejected_boots=rejected)
    print(json.dumps(result, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    setup = commands.add_parser("prepare")
    setup.add_argument("--with-state", action="store_true",
                       help="also prepare a separate empty-profile comparison on the system drive")
    for flag in ("--out", "--exe", "--small", "--big"):
        setup.add_argument(flag, required=True, type=Path)
    for name in ("collect", "report"):
        command = commands.add_parser(name)
        command.add_argument("mode", choices=COUNTS)
        command.add_argument("--state", choices=("disabled", "empty"), default="disabled")
        command.add_argument("--expected", type=int, choices=SIZES, required=True)
        command.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    series = args.out
    try:
        if args.command == "prepare":
            prepare(args)
            return
        series = series_path(args, args.expected)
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
