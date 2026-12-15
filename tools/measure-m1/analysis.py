"""Validate the raw M1 records before computing any series statistics."""

import json
import math
import re
from statistics import median
from uuid import UUID


COUNTS = {"warm": 30, "after-reboot": 5, "scroll": 5}
SIZES = (1000, 100000)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def positive(value, label, integer=False):
    types = (int,) if integer else (int, float)
    require(type(value) in types and math.isfinite(value) and value > 0, label)
    return value


def load(path):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), f"duplicate key in {path}")
        return obj

    def finite(text):
        number = float(text)
        require(math.isfinite(number), f"nonfinite number in {path}")
        return number

    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique,
                      parse_float=finite, parse_constant=finite)


def check_scroll(scroll, complete_ms):
    start = positive(scroll["start_ms"], "scroll start")
    end = positive(scroll["end_ms"], "scroll end")
    require(start >= complete_ms and end - start >= 3000, "short or premature scroll")
    costs = scroll["attempts_ms"]
    require(isinstance(costs, list) and len(costs) >= 100, "insufficient wheel frames")
    successes = [positive(c, "draw cost") for c in costs if c is not None]
    require(successes and sum(successes) <= end - start + 1, "invalid scroll costs")
    require(positive(scroll["moved_frames"], "movement", True) == len(successes),
            "stationary scroll frames")
    require((len(costs) - len(successes)) * 100 <= len(costs), "over 1% missed presents")
    drawn = positive(scroll["drawn_rows"], "drawn rows", True)
    files = positive(scroll["file_rows"], "file rows", True)
    minimum = positive(scroll["min_file_rows"], "empty file frame", True)
    require(minimum * len(successes) <= drawn == files, "scroll must cover file rows only")
    hits = sum(c <= 8 for c in successes)
    return {
        "attempts": len(costs),
        "missed_presents": len(costs) - len(successes),
        "file_rows": files,
        "file_row_share": files / drawn,
        "within_8ms": hits,
        "percent": 100 * hits / len(costs),
        "p95_ms": sorted(successes)[math.ceil(.95 * len(successes)) - 1],
        "max_ms": max(successes),
    }


def check_client(app, mode):
    client = app.get("client")
    require(isinstance(client, dict), "missing client conditions")
    size = client.get("logical_size")
    require(isinstance(size, list) and len(size) == 2, "invalid logical size")
    for dimension in size:
        positive(dimension, "invalid client dimension")
    # Look A hides below 700. Height includes chrome, pin heading, seven rows
    # (last gap excluded), and status. Geometry alone is not paint evidence.
    require(size[0] >= 700 and size[1] >= 343 and client.get("sidebar_width") == 240
            and type(client.get("painted_pins")) is int and client["painted_pins"] == 7,
            "missing or clipped sidebar")
    require(app.get("final_watch") == "active_local", "missing active local watch")
    positive(client.get("scale"), "invalid client scale")
    require(client.get("dark") is False and client.get("background") is True
            and client.get("a11y_compiled") is True, "invalid client flags")
    calls = app.get("accessibility_tree_calls")
    require(type(calls) is int and calls >= 0, "invalid accessibility tree count")
    if mode == "scroll":
        during = app["scroll"].get("accessibility_tree_calls")
        require(type(during) is int and 0 <= during <= calls, "invalid scroll accessibility count")


def check_interval(app, key, before, after):
    interval = app.get(key)
    require(isinstance(interval, dict), f"missing {key}")
    start, end, duration = [positive(interval.get(k), key)
                            for k in ("start_ms", "end_ms", "duration_ms")]
    require(before <= start < end <= after
            and math.isclose(end - start, duration, rel_tol=0, abs_tol=1e-8),
            f"invalid {key} interval")


def validate(record, mode, expected):
    require(record["mode"] == mode and expected in SIZES, "wrong series")
    require(mode != "scroll" or expected == 100000, "scroll needs 100k")
    require(record["expected"] == expected and type(record["exit"]) is int
            and record["exit"] == 0, "failed launch")
    require(UUID(record["boot"]).int and UUID(record["id"]).int, "invalid identity")
    positive(record["exe_bytes"], "exe size", True)
    require(re.fullmatch("[0-9a-f]{64}", record["sha256"]), "exe hash")
    app = record["app"]
    require(app["schema"] == "mdfile-m1-v1" and app["status"] == "ok"
            and app["id"] == record["id"] and app["mode"] == mode, "bad app result")
    check_client(app, mode)
    state = record.get("state")
    require(state in ("disabled", "empty") and app.get("state") == state, "wrong state mode")
    enabled = state == "empty"
    require(app.get("session_open") is enabled and app.get("widths_started") is enabled,
            "wrong settings workers")
    trace = app["startup"]
    require(trace["origin"] == "process_start", "missing creation clock")
    marks = trace["marks"]
    stages = ["main", "window"] + (["settings"] if enabled else []) + ["first_draw", "first_frame"]
    require([m["stage"] for m in marks] == stages,
            "review startup stages")
    times = [positive(m["ms"], "startup time") for m in marks]
    require(times == sorted(times), "unordered startup")
    first = positive(app["first_frame"], "first frame", True)
    usable, complete = app["usable"], app["complete"]
    for mark in (usable, complete):
        positive(mark["ms"], "presentation time")
        positive(mark["frame"], "presentation frame", True)
        positive(mark["rows"], "rows", True)
    require(usable["rows"] <= expected == complete["rows"], "wrong visible row count")
    # Only startup trace marks round to 0.01 ms. Keep every other bound exact.
    half_tick = 0.005
    first_lower = times[-1] - half_tick
    require(first < usable["frame"] and first_lower <= usable["ms"], "rows before navigation")
    check_interval(app, "preflight", times[0] - half_tick, times[1] + half_tick)
    check_interval(app, "post_present_checks", first_lower, usable["ms"])
    if usable["kind"] == "streamed":
        require(usable["frame"] < complete["frame"] and usable["ms"] < complete["ms"],
                "stream did not precede completion")
    else:
        require(usable["kind"] == "complete" and all(
            usable[k] == complete[k] for k in ("frame", "rows", "ms")
        ), "bad first usable presentation")
    if mode == "scroll":
        return check_scroll(app["scroll"], complete["ms"])
    require("scroll" not in app, "scroll during startup")
    launch, created, returned = [
        positive(record[key], key, True) for key in ("launch_ft", "created_ft", "returned_ft")
    ]
    require(launch <= created <= returned and returned - launch < 60 * 10_000_000,
            "process creation outside external launch window")
    age = positive(record["sample_ms"], "sample age")
    require(3000 <= age <= 3100, "invalid 3 s sample")
    positive(record["private_bytes"], "private commit", True)
    return (created - launch) / 10_000


def stats(values):
    return {"median": median(values), "worst": max(values)}


def callback_stats(samples):
    counts = [sample["accessibility_tree_calls"] for sample in samples]
    return dict(per_run=counts, total=sum(counts), median=median(counts), maximum=max(counts))


def summarize(records, mode, expected):
    require(len(records) == COUNTS[mode], f"need exactly {COUNTS[mode]} {mode} samples")
    runs = [validate(r, mode, expected) for r in records]
    require(len({UUID(r["id"]) for r in records}) == len(records), "duplicate run")
    boots = {UUID(r["boot"]) for r in records}
    require(len(boots) == (len(records) if mode == "after-reboot" else 1), "boot count")
    for key in ("exe_bytes", "sha256", "fixture", "state", "campaign"):
        require(len({r[key] for r in records}) == 1, f"mixed {key}")
    apps = [r["app"] for r in records]
    client = apps[0]["client"]
    require(all(app["client"] == client for app in apps), "mixed client conditions")
    accessibility = dict(tree_calls=callback_stats(apps))
    result = dict(mode=mode, expected=expected, samples=len(records),
                  state=records[0]["state"], campaign=records[0]["campaign"],
                  client=client, accessibility=accessibility, final_watch=apps[0]["final_watch"],
                  exe_bytes=records[0]["exe_bytes"], sha256=records[0]["sha256"])
    for key in ("preflight", "post_present_checks"):
        per_run = [app[key] for app in apps]
        result[key] = dict(per_run=per_run, duration_ms=stats([i["duration_ms"] for i in per_run]))
    if result["state"] == "empty":
        marks = [a["startup"]["marks"] for a in apps]
        result["window_to_settings_ms"] = stats([round(m[2]["ms"] - m[1]["ms"], 2) for m in marks])
    if mode == "scroll":
        accessibility["scroll_tree_calls"] = callback_stats(a["scroll"] for a in apps)
        result.update(runs=runs, lowest_percent=min(r["percent"] for r in runs),
                      p95_ms=stats([r["p95_ms"] for r in runs]),
                      max_ms=stats([r["max_ms"] for r in runs]),
                      passing_runs=sum(r["percent"] >= 95 for r in runs))
        return result

    frames = [a["startup"]["marks"][-1]["ms"] for a in apps]
    external = [round(delay + frame, 4) for delay, frame in zip(runs, frames)]
    streamed = [a["usable"]["ms"] for a in apps if a["usable"]["kind"] == "streamed"]
    result.update(first_frame_ms=stats(frames),
                  launch_to_creation_ms=stats(runs),
                  launch_to_first_host_visible_ms=stats(external),
                  usable_ms=stats([a["usable"]["ms"] for a in apps]),
                  streamed_count=len(streamed),
                  streamed_ms=stats(streamed) if len(streamed) == len(apps) else None,
                  complete_ms=stats([a["complete"]["ms"] for a in apps]),
                  private_bytes=stats([r["private_bytes"] for r in records]),
                  complete_by_3s=sum(a["complete"]["ms"] <= 3000 for a in apps))
    if mode == "warm" and expected == 1000:
        result["first_100ms_and_complete_by_next"] = sum(
            ms <= 100 and a["complete"]["frame"] <= a["first_frame"] + 1
            for ms, a in zip(frames, apps)
        )
    if mode == "after-reboot":
        result["external_first_under_150ms"] = sum(ms < 150 for ms in external)
        result["external_first_within_300ms"] = sum(ms <= 300 for ms in external)
    return result
