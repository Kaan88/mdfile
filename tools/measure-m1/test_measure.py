"""Synthetic protocol and orchestration tests. Never launch a program."""

import ctypes
import io
import json
from copy import copy
from contextlib import redirect_stdout
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
from uuid import uuid4

from analysis import load, summarize, validate
import measure


def synthetic(mode="warm", expected=100000, state="disabled"):
    token = str(uuid4())
    marks = [dict(stage=s, ms=t) for s, t in zip(
        ("main", "window", "first_draw", "first_frame"), (4, 30, 35, 50))]
    enabled = state == "empty"
    if enabled:
        marks.insert(2, dict(stage="settings", ms=32))
    app = dict(schema="mdfile-m1-v1", id=token, status="ok", mode=mode,
               state=state, session_open=enabled, widths_started=enabled,
               preflight=dict(start_ms=5, end_ms=7, duration_ms=2),
               post_present_checks=dict(start_ms=51, end_ms=52, duration_ms=1),
               client=dict(logical_size=[1280, 800], scale=1.25, dark=False,
                           sidebar_width=240., painted_pins=7,
                           background=True, a11y_compiled=True),
               final_watch="active_local",
               accessibility_tree_calls=0,
               startup=dict(origin="process_start", marks=marks), first_frame=1,
               usable=dict(kind="streamed", frame=2, rows=8, ms=70),
               complete=dict(frame=4, rows=expected, ms=220))
    return dict(id=token, app=app, mode=mode, expected=expected, exit=0,
                state=state, campaign="synthetic",
                launch_ft=100, created_ft=150, returned_ft=200,
                sample_ms=3001, private_bytes=12345, exe_bytes=300, sha256="a"*64,
                fixture="synthetic", boot=str(uuid4()))


class Series(unittest.TestCase):
    def test_preflight_evidence_and_unadjusted_times(self):
        for state in ("disabled", "empty"):
            rows = [synthetic("after-reboot", state=state) for _ in range(5)]
            for i, row in enumerate(rows):
                row["app"]["preflight"].update(end_ms=7+i, duration_ms=2+i)
            result = summarize(rows, "after-reboot", 100000)
            self.assertEqual(result["preflight"]["duration_ms"], dict(median=4, worst=6))
            self.assertEqual(result["preflight"]["per_run"], [r["app"]["preflight"] for r in rows])
            self.assertEqual(result["post_present_checks"]["duration_ms"]["worst"], 1)
            self.assertEqual(result["first_frame_ms"]["median"], 50)
            self.assertEqual(result["launch_to_first_host_visible_ms"]["median"], 50.005)
            for key, start, end, duration in [
                ("preflight", 3, 7, 4), ("preflight", 5, 31, 26), ("preflight", 8, 7, 1),
                ("preflight", 5, 7, 3), ("preflight", 5, 7, True),
                ("post_present_checks", 49, 51, 2), ("post_present_checks", 52, 71, 19),
            ]:
                row = synthetic(state=state)
                row["app"][key] = dict(start_ms=start, end_ms=end, duration_ms=duration)
                with self.assertRaisesRegex(ValueError, key):
                    validate(row, "warm", 100000)

    def test_state_evidence(self):
        rows = [synthetic("after-reboot", state="empty") for _ in range(5)]
        result = summarize(rows, "after-reboot", 100000)
        self.assertEqual(result["state"], "empty")
        self.assertEqual(result["window_to_settings_ms"], dict(median=2, worst=2))
        for key in ("session_open", "widths_started", "state"):
            row = synthetic(state="empty")
            row["app"][key] = False
            with self.assertRaises(ValueError):
                validate(row, "warm", 100000)
        row = synthetic(state="empty")
        row["app"]["startup"]["marks"].pop(2)
        with self.assertRaisesRegex(ValueError, "startup stages"):
            validate(row, "warm", 100000)
        rows[0] = synthetic("after-reboot")
        with self.assertRaisesRegex(ValueError, "mixed state"):
            summarize(rows, "after-reboot", 100000)

    def test_external_clock_thresholds(self):
        rows = [synthetic("after-reboot") for _ in range(5)]
        for row, delay in zip(rows, (0, 99, 100, 250, 251)):
            row["created_ft"] = row["launch_ft"] + delay * 10000
            row["returned_ft"] = row["created_ft"] + 50
        result = summarize(rows, "after-reboot", 100000)
        self.assertEqual(result["first_frame_ms"]["worst"], 50)
        self.assertEqual(result["launch_to_first_host_visible_ms"], dict(median=150, worst=301))
        self.assertEqual(result["external_first_under_150ms"], 2)
        self.assertEqual(result["external_first_within_300ms"], 4)

    def test_warm(self):
        rows = [synthetic() for _ in range(30)]
        for i, row in enumerate(rows):
            row["boot"] = rows[0]["boot"]
            row["app"]["complete"]["ms"] += i
        result = summarize(rows, "warm", 100000)
        self.assertEqual(result["complete_ms"], dict(median=234.5, worst=249))
        app = rows[0]["app"]
        app["usable"] = dict(app["complete"], kind="complete")
        self.assertIsNone(summarize(rows, "warm", 100000)["streamed_ms"])
        for bad in (rows[:-1], rows + [synthetic()], rows[1:] + [rows[1]]):
            with self.assertRaises(ValueError):
                summarize(bad, "warm", 100000)

    def test_reject(self):
        for keys, bad in [
            (("app", "status"), "timeout"), (("exit",), 1),
            (("app", "client"), None),
            (("app", "client", "scale"), 0),
            (("app", "client", "logical_size"), [1280, False]),
            (("app", "client", "logical_size"), [1280]),
            (("app", "client", "background"), False),
            (("app", "client", "dark"), 1),
            (("app", "client", "a11y_compiled"), "true"),
            (("app", "client", "a11y_compiled"), False),
            (("app", "accessibility_tree_calls"), True),
            (("app", "accessibility_tree_calls"), -1),
            (("app", "startup", "origin"), "main"),
            (("app", "complete", "rows"), 99999),
            (("app", "usable", "ms"), float("nan")),
            (("app", "usable", "frame"), 4),
            (("sample_ms",), 3101), (("private_bytes",), True),
            (("launch_ft",), 151), (("created_ft",), 201), (("returned_ft",), 0),
            (("created_ft",), 150.5), (("returned_ft",), 600000100),
        ]:
            row = synthetic()
            obj = row
            for key in keys[:-1]:
                obj = obj[key]
            obj[keys[-1]] = bad
            with self.subTest(keys=keys), self.assertRaises(ValueError):
                validate(row, "warm", 100000)

    def test_sidebar_and_final_watch_are_required(self):
        for key, values in [("sidebar_width", (0, 239, "240")), ("painted_pins", (0, 6, 8, 7.0)),
                            ("logical_size", ([699, 800], [1280, 342])),
                            ("final_watch", ("pending", "failed", "active_remote", True))]:
            for value in (*values, None):
                row = synthetic()
                obj = row["app"] if key == "final_watch" else row["app"]["client"]
                if value is None:
                    del obj[key]
                else:
                    obj[key] = value
                with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                    validate(row, "warm", 100000)

    def test_uniform_dark_series_is_not_a_light_measurement(self):
        rows = [synthetic("after-reboot") for _ in range(5)]
        for row in rows:
            row["app"]["client"]["dark"] = True
        with self.assertRaisesRegex(ValueError, "invalid client flags"):
            summarize(rows, "after-reboot", 100000)

    def test_series_conditions(self):
        rows = [synthetic("after-reboot") for _ in range(5)]
        app = rows[0]["app"]
        for key, value in (("scale", 1.5), ("logical_size", [800, 600])):
            original = app["client"][key]
            app["client"][key] = value
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "mixed client"):
                summarize(rows, "after-reboot", 100000)
            app["client"][key] = original
        app["accessibility_tree_calls"] = 2
        result = summarize(rows, "after-reboot", 100000)
        self.assertEqual(result["client"], app["client"])
        self.assertEqual(result["final_watch"], "active_local")
        self.assertEqual(result["accessibility"]["tree_calls"],
                         dict(per_run=[2, 0, 0, 0, 0], total=2, median=0, maximum=2))
        del app["accessibility_tree_calls"]
        with self.assertRaisesRegex(ValueError, "tree count"):
            validate(rows[0], "after-reboot", 100000)

    def test_only_startup_marks_are_rounded(self):
        row = synthetic("scroll", state="empty")
        app = row["app"]
        # The first frame at 49.996 ms appears as 50.00 in the startup trace.
        app["post_present_checks"].update(start_ms=49.997, end_ms=49.998, duration_ms=.001)
        app["usable"]["ms"] = 49.999
        app["complete"]["ms"] = 417.048
        scroll = app["scroll"] = dict(start_ms=417.04895, end_ms=3417.049,
                                      accessibility_tree_calls=0, moved_frames=100,
                                      drawn_rows=2000, file_rows=2000, min_file_rows=20,
                                      attempts_ms=[8]*100)
        validate(row, "scroll", 100000)
        for obj, key, bad, reason in [
            (app["usable"], "ms", 49.994, "rows before navigation"),
            (app["usable"], "ms", 49.9979, "post_present_checks"),
            (app["usable"], "ms", 417.048, "stream did not precede"),
            (scroll, "start_ms", 417.04799, "premature scroll"),
            (scroll, "end_ms", 3417.04894, "short or premature"),
        ]:
            original = obj[key]
            obj[key] = bad
            with self.subTest(key=key, bad=bad), self.assertRaisesRegex(ValueError, reason):
                validate(row, "scroll", 100000)
            obj[key] = original

    def test_scroll(self):
        rows = [synthetic("scroll") for _ in range(5)]
        for row in rows:
            row["boot"] = rows[0]["boot"]
            row["app"]["scroll"] = dict(start_ms=1000, end_ms=4000, moved_frames=99,
                                        accessibility_tree_calls=0,
                                        drawn_rows=1980, file_rows=1980, min_file_rows=20,
                                        attempts_ms=[8]*95 + [9]*4 + [None])
        rows[0]["app"]["scroll"]["attempts_ms"][0] = 8.001
        rows[0]["app"]["accessibility_tree_calls"] = 4
        rows[0]["app"]["scroll"]["accessibility_tree_calls"] = 3
        result = summarize(rows, "scroll", 100000)
        self.assertEqual(result["accessibility"]["scroll_tree_calls"],
                         dict(per_run=[3, 0, 0, 0, 0], total=3, median=0, maximum=3))
        self.assertEqual(result["accessibility"]["tree_calls"]["total"], 4)
        self.assertEqual(result["lowest_percent"], 94)
        self.assertEqual(result["passing_runs"], 4)
        scroll = rows[0]["app"]["scroll"]
        for bad in (None, -1, 5, True):
            scroll["accessibility_tree_calls"] = bad
            with self.assertRaisesRegex(ValueError, "scroll accessibility"):
                validate(rows[0], "scroll", 100000)
        scroll["accessibility_tree_calls"] = 3
        scroll["min_file_rows"] = 0
        with self.assertRaisesRegex(ValueError, "empty file frame"):
            summarize(rows, "scroll", 100000)
        scroll["min_file_rows"] = 20
        scroll["file_rows"] -= 1
        with self.assertRaisesRegex(ValueError, "file rows"):
            summarize(rows, "scroll", 100000)
        scroll["file_rows"] += 1
        scroll["attempts_ms"][0] = None
        scroll["moved_frames"] -= 1
        with self.assertRaisesRegex(ValueError, "1%"):
            summarize(rows, "scroll", 100000)
        rows[0]["app"]["scroll"]["end_ms"] -= 1
        with self.assertRaises(ValueError):
            summarize(rows, "scroll", 100000)


@unittest.skipUnless(measure.os.name == "nt", "Windows file sharing")
class Campaign(unittest.TestCase):
    def setUp(self):
        self.clock = patch("measure.windows_sample.filetime", return_value=100)
        self.clock.start()
        self.addCleanup(self.clock.stop)
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        out = Path(temp.name)
        self.args = SimpleNamespace(exe=out / "mdfile.exe", small=out / "small", big=out / "big",
                                    mode="after-reboot", expected=1000, out=out / "campaign",
                                    state="disabled", with_state=False)
        self.args.small.mkdir()
        self.args.big.mkdir()
        self.args.exe.write_bytes(b"synthetic")
        with patch("measure.windows_sample.boot_id", return_value=str(uuid4())):
            measure.prepare(self.args)
        measure.campaign(self.args)
        self.series = self.args.out / "after-reboot-1000"

    def fake_child(self, *argv, cwd, **kwargs):
        for name in ("USERPROFILE", "APPDATA", "LOCALAPPDATA"):
            self.assertEqual(kwargs["env"][name], str(cwd / "profile"))
        request = load(cwd / "request.json")
        self.assertEqual(json.loads(kwargs["env"]["MDFILE_M1_REQUEST"]), request)
        self.assertEqual(kwargs["env"]["MDFILE_SKIP_DISCOVERY"], "1")
        self.assertNotIn("MDFILE_NO_STATE", kwargs["env"])
        app = synthetic(request["mode"], request["expected"], request["state"])["app"]
        app["id"] = request["id"]
        measure.write(cwd / "result.json", app)
        return Mock(pid=123, **{"wait.return_value": 0, "poll.return_value": 0})

    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    @patch("measure.windows_sample.boot_id")
    def test_shared_boot_distinct_campaign(self, boot, popen, sample):
        args = copy(self.args)
        args.state = "empty"
        with self.assertRaisesRegex(ValueError, "--with-state"):
            measure.campaign(args)
        args.out = args.out.with_name("paired")
        args.with_state = True
        boot.return_value = str(uuid4())
        other = "Y:" if args.out.drive.upper() == "Z:" else "Z:"
        with patch.dict(measure.os.environ, SystemRoot=other + r"\Windows"):
            with self.assertRaisesRegex(ValueError, "system drive"):
                measure.prepare(args)
        self.enterContext(patch.dict(measure.os.environ, SystemRoot=args.out.drive + r"\Windows"))
        measure.prepare(args)
        boot.return_value = str(uuid4())
        series = measure.series_path(args, 1000)
        with patch.dict(measure.os.environ, MDFILE_NO_STATE="1"):
            with self.assertRaisesRegex(ValueError, "MDFILE_NO_STATE"):
                measure.collect(args, series)
        self.assertFalse(series.exists())
        popen.side_effect = self.fake_child
        with patch.dict(measure.os.environ), redirect_stdout(io.StringIO()):
            measure.os.environ.pop("MDFILE_NO_STATE", None)
            measure.collect(args, series)
            row, = measure.records(args, series)
            self.assertEqual(row["campaign"], args.manifest["comparison"]["campaign"])
            self.assertEqual(row["app"]["state"], "empty")
            args.state = "disabled"
            with self.assertRaises(FileExistsError):
                measure.collect(args, measure.series_path(args, 1000))
        popen.assert_called_once()

    def test_marker_collision_cleanup(self):
        path = self.args.out / "boot-example.json"
        measure.write(path, {"first": True})
        with self.assertRaises(FileExistsError):
            measure.write(path, {"second": True})
        self.assertEqual(load(path), {"first": True})
        self.assertEqual(list(self.args.out.glob("*.tmp")), [])
        existing = self.args.out / f".{path.name}-occupied.tmp"
        existing.write_bytes(b"another writer")
        with patch("measure.uuid4", return_value="occupied"), self.assertRaises(FileExistsError):
            measure.write(path, {}, replace=True)
        self.assertEqual(existing.read_bytes(), b"another writer")
        with patch("measure.os.fsync", side_effect=OSError("full")), self.assertRaises(OSError):
            measure.write(path, {}, replace=True)
        self.assertEqual(list(self.args.out.glob("*.tmp")), [existing])
        self.assertEqual(load(path), {"first": True})

    @patch("measure.windows_sample.boot_id")
    @patch("measure.subprocess.Popen")
    def test_case_mismatch_before_reservation(self, popen, boot):
        args = copy(self.args)
        args.out = args.out.with_name(args.out.name.upper())
        self.assertEqual(args.out, self.args.out)  # Windows Path folds case.
        with self.assertRaisesRegex(ValueError, "exact prepared"):
            measure.collect(args, args.out / self.series.name)
        boot.assert_not_called()
        popen.assert_not_called()
        self.assertFalse(self.series.exists())
        self.assertEqual(list(args.out.glob("boot-*.json")), [])

    @patch("measure.windows_sample.boot_id")
    @patch("measure.subprocess.Popen")
    def test_reparse_series_pending_and_fresh_directories(self, popen, boot):
        args = self.args
        boot.return_value = str(uuid4())
        pending = str(uuid4())
        directory = self.series / f"run-{pending}"
        directory.mkdir(parents=True)
        marker = args.out / f"boot-{pending}.json"
        measure.write(marker, dict(measure.marker(args, pending, 1), state="pending"))
        original = Path.lstat

        def flagged(path):
            if path == redirected:
                return SimpleNamespace(st_file_attributes=1024)
            return original(path)

        for redirected in (self.series, directory):
            with patch.object(Path, "lstat", flagged), self.assertRaisesRegex(ValueError, "reparse"):
                measure.collect(args, self.series)
            self.assertEqual(load(marker)["state"], "pending")
            self.assertEqual(list(directory.iterdir()), [])
            self.assertFalse((args.out / f"boot-{boot.return_value}.json").exists())
        for index, leaf in enumerate(("", "profile")):
            fresh = self.series / f"fresh-{index}"
            redirected = fresh / leaf
            with patch.object(Path, "lstat", flagged), self.assertRaisesRegex(ValueError, "reparse"):
                measure.launch(fresh, args, boot.return_value, 1)
            self.assertFalse((fresh / "request.json").exists())
        popen.assert_not_called()

    @patch("measure.subprocess.Popen")
    @patch("measure.windows_sample.sample")
    @patch("measure.windows_sample.boot_id")
    def test_manual_boot(self, boot, sample, popen):
        args = self.args
        sample.return_value = dict(created_ft=100, sample_ms=3002, private_bytes=4321)
        popen.side_effect = self.fake_child
        series = args.out / "after-reboot-1000"
        failed = boot.return_value = str(uuid4())
        with patch("measure.launch", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
            measure.collect(args, series)
        with redirect_stdout(io.StringIO()):
            for _ in range(5):
                boot.return_value = str(uuid4())
                measure.collect(args, series)
        with redirect_stdout(io.StringIO()) as out:
            measure.report(args, series)
        result = json.loads(out.getvalue())
        self.assertEqual(result["samples"], 5)
        self.assertEqual(result["rejected_count"], 1)
        self.assertEqual(result["rejected_boots"], [
            dict(boot=failed, index=1, reason="interrupted collection")])
        rows = measure.records(args, series)
        args.expected = 100000
        with self.assertRaises(FileExistsError):
            measure.collect(args, args.out / "after-reboot-100000")
        self.assertEqual(popen.call_count, 5)
        rows[0]["boot"] = rows[1]["boot"]
        with self.assertRaises(ValueError):
            summarize(rows, args.mode, 1000)

    @patch("measure.windows_sample.boot_id")
    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    def test_lock_and_pin(self, popen, sample, boot):
        args = self.args
        boot.return_value = str(uuid4())
        original_write = measure.write

        def contend():
            for mode in measure.COUNTS:
                other = copy(args)
                other.mode = mode
                other.expected = 100000
                with self.assertRaises(OSError) as caught:
                    measure.collect(other, args.out / f"{mode}-100000")
                self.assertEqual(caught.exception.winerror, 32)

        def child(*argv, **kwargs):
            contend()
            with self.assertRaises(PermissionError):
                args.exe.rename(args.exe.with_suffix(".old"))
            with self.assertRaises(PermissionError):
                args.exe.write_bytes(b"replacement")
            return self.fake_child(*argv, **kwargs)

        def persist(path, data, **kwargs):
            if path.name == "accepted.json":
                contend()
            original_write(path, data, **kwargs)

        popen.side_effect = child
        with patch("measure.write", side_effect=persist), redirect_stdout(io.StringIO()):
            measure.collect(args, self.series)
        self.assertEqual(popen.call_count, 1)
        with self.assertRaises(FileExistsError):
            measure.collect(args, self.series)

    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    def test_image_digest_and_replacement(self, popen, sample):
        args = self.args
        popen.side_effect = self.fake_child
        args.exe.write_bytes(b"same size")
        with self.assertRaisesRegex(ValueError, "sha256"):
            measure.launch(args.out / "changed", args, str(uuid4()), 1)
        args.exe.rename(args.exe.with_suffix(".old"))
        args.exe.write_bytes(b"synthetic")
        with self.assertRaisesRegex(ValueError, "replaced"):
            measure.launch(args.out / "swapped", args, str(uuid4()), 1)
        self.assertEqual(popen.call_count, 1)

    @patch("measure.windows_sample.boot_id")
    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    def test_interrupted_cold(self, popen, sample, boot):
        args = self.args
        boot.return_value = args.manifest["prepared_boot"]
        with self.assertRaisesRegex(ValueError, "reboot after prepare"):
            measure.collect(args, self.series)
        popen.assert_not_called()
        lost = str(uuid4())
        path = args.out / f"boot-{lost}.json"
        measure.write(path, dict(measure.marker(args, lost, 1), state="pending"))
        with self.assertRaisesRegex(ValueError, "pending"):
            measure.records(args, self.series)
        boot.return_value = lost
        with patch("sys.stderr", new_callable=io.StringIO) as err, self.assertRaises(FileExistsError):
            measure.collect(args, self.series)
        self.assertIn("as rejected", err.getvalue())
        self.assertEqual(load(path)["state"], "rejected")
        popen.side_effect = self.fake_child
        boot.return_value = str(uuid4())
        original_write = measure.write

        def fail_save(path, data, **kwargs):
            if path.name == "accepted.json":
                raise OSError("disk full")
            original_write(path, data, **kwargs)

        with patch("measure.write", side_effect=fail_save), self.assertRaisesRegex(OSError, "disk full"):
            measure.collect(args, self.series)
        self.assertEqual(load(args.out / f"boot-{boot.return_value}.json")["state"], "rejected")
        boot.return_value = str(uuid4())
        with patch("measure.settle", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
            measure.collect(args, self.series)
        with patch("sys.stderr", new_callable=io.StringIO) as err:
            self.assertEqual(len(measure.records(args, self.series, recover=True)), 1)
        self.assertIn("as accepted", err.getvalue())
        saved = self.series / f"run-{boot.return_value}"
        saved.rename(args.out / "missing")
        with self.assertRaisesRegex(ValueError, "lost accepted"):
            measure.records(args, self.series, recover=True)
        (args.out / "missing").rename(saved)
        (args.out / f"boot-{boot.return_value}.json").unlink()
        with self.assertRaisesRegex(ValueError, "directories"):
            measure.records(args, self.series)

    @patch("measure.windows_sample.boot_id")
    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    def test_stale_files(self, popen, sample, boot):
        args = self.args
        args.mode = "warm"
        series = args.out / "warm-1000"
        popen.side_effect = self.fake_child
        boot.return_value = str(uuid4())
        with patch.dict(measure.COUNTS, warm=2):
            measure.collect(args, series)
            self.assertEqual(len(measure.records(args, series)), 2)
            first = series / "run-01"
            misplaced = series / "run-03"
            first.rename(misplaced)
            with self.assertRaisesRegex(ValueError, "directories"):
                measure.records(args, series)
            misplaced.rename(first)
            for filename, key in [
                (first / "request.json", "campaign"),
                (first / "request.json", "index"),
                (first / "result.json", "id"),
                (first / "accepted.json", "id"),
                (first / "accepted.json", "sha256"),
                (args.out / f"boot-{boot.return_value}.json", "boot"),
            ]:
                old = load(filename)
                filename.write_text(json.dumps(dict(old, **{key: "stale"})))
                with self.subTest(file=filename, key=key), self.assertRaises(ValueError):
                    measure.records(args, series)
                filename.write_text(json.dumps(old))

    def test_invalid_paths(self):
        args = copy(self.args)
        args.out = args.big / "nested"
        with self.assertRaisesRegex(ValueError, "overlapping"):
            measure.prepare(args)
        self.assertFalse(args.out.exists())
        for path in (Path("relative"), Path("X:/"), Path("//invalid/share/folder"),
                     Path("X:/alias/../folder"), Path("X:/fixture.")):
            with self.assertRaises(ValueError):
                measure.windows_sample.check_local(path)
        with patch("measure.windows_sample.c.WinDLL") as dll:
            kernel = dll.return_value

            def device(drive, ptr, size):
                ptr.value = r"\Device\Mup\example"
                return True

            kernel.QueryDosDeviceW.side_effect = device
            with self.assertRaisesRegex(ValueError, "fixed disk"):
                measure.windows_sample.check_local(args.small)
        with patch.object(Path, "lstat", return_value=SimpleNamespace(st_file_attributes=1024)):
            with self.assertRaisesRegex(ValueError, "reparse"):
                measure.windows_sample.check_local(args.small)

    @patch("measure.windows_sample.sample", return_value=dict(created_ft=100, sample_ms=3001, private_bytes=88))
    @patch("measure.subprocess.Popen")
    def test_nonfinite_rejected(self, popen, sample):
        popen.return_value.pid = 123
        popen.return_value.wait.return_value = 0
        popen.return_value.poll.return_value = 0
        for index, token in enumerate(("NaN", "Infinity", "-Infinity", "1e999")):
            directory = self.args.out / str(index)

            def invalid(*argv, cwd, **kwargs):
                (cwd / "result.json").write_text('{"ignored":' + token + '}')
                return popen.return_value

            popen.side_effect = invalid
            with self.assertRaisesRegex(ValueError, "nonfinite"):
                measure.launch(directory, self.args, str(uuid4()), 1)
            self.assertIn("nonfinite", load(directory / "rejected.json")["reason"])
            self.assertFalse((directory / "accepted.json").exists())

    @patch("measure.windows_sample.sample", side_effect=OSError("probe failed"))
    @patch("measure.subprocess.Popen")
    def test_sampling_failure(self, popen, sample):
        child = popen.return_value
        child.pid = 123
        child.poll.return_value = None
        with self.assertRaisesRegex(OSError, "probe failed"):
            measure.launch(self.args.out / "failed", self.args, str(uuid4()), 1)
        child.kill.assert_called_once()
        child.wait.assert_called_once_with(timeout=5)
        self.assertIn("probe failed", load(self.args.out / "failed/rejected.json")["reason"])

    @patch("measure.windows_sample.sample", side_effect=RuntimeError("exited before memory sample"))
    @patch("measure.subprocess.Popen")
    def test_early_child_diagnostics(self, popen, sample):
        child = Mock(pid=123)

        def fail(*argv, stdout, **kwargs):
            stdout.write(b"mdfile measurement: item error during measured read\n")
            return child

        popen.side_effect = fail
        for code in (1, 0):
            child.poll.return_value = code
            directory = self.args.out / f"early-{code}"
            with self.assertRaisesRegex(RuntimeError, f"child exit {code}: mdfile measurement:"):
                measure.launch(directory, self.args, str(uuid4()), 1)
            reason = load(directory / "rejected.json")["reason"]
            self.assertIn(f"child exit {code}", reason)
            self.assertIn("item error during measured read", reason)
            self.assertIn("exited before memory sample", reason)
            child.kill.assert_not_called()

    @patch("measure.subprocess.Popen")
    def test_timeout(self, popen):
        args = self.args
        args.mode = "scroll"
        args.expected = 100000
        child = popen.return_value
        child.pid = 123
        child.poll.return_value = None
        child.wait.side_effect = [subprocess.TimeoutExpired("mock", 60), 1]
        with self.assertRaises(subprocess.TimeoutExpired):
            measure.launch(args.out / "run-1", args, str(uuid4()), 1)
        child.kill.assert_called_once()
        self.assertFalse((args.out / "run-1/accepted.json").exists())
        self.assertTrue((args.out / "run-1/rejected.json").exists())

    @unittest.skipUnless(measure.os.name == "nt", "Windows API mock")
    @patch("measure.windows_sample.time.sleep")
    @patch("measure.windows_sample.c.WinDLL")
    def test_private_commit(self, dll, sleep):
        self.clock.stop()  # restore the real FILETIME wrapper; kernel32 remains mocked
        kernel = dll.return_value
        kernel.OpenProcess.return_value = 55
        clock = iter([100, 600, 3101, 3102])

        def timestamp(ptr):
            ctypes.cast(ptr, ctypes.POINTER(ctypes.c_uint64))[0] = next(clock) * 10000

        def memory(handle, ptr, size):
            counters = ctypes.cast(ptr, ctypes.POINTER(measure.windows_sample.Counters)).contents
            counters.WorkingSetSize = 777
            counters.PrivateUsage = 888
            return True

        kernel.GetSystemTimePreciseAsFileTime.side_effect = timestamp
        def creation(handle, created, *unused):
            timestamp(created)
            return True

        kernel.GetProcessTimes.side_effect = creation
        kernel.K32GetProcessMemoryInfo.side_effect = memory
        child = Mock(pid=123, **{"poll.return_value": None})
        self.assertEqual(measure.windows_sample.sample(child),
                         dict(created_ft=1000000, sample_ms=3002, private_bytes=888))
        sleep.assert_called_once_with(2.5)
        kernel.CloseHandle.assert_called_once()


if __name__ == "__main__":
    unittest.main()
