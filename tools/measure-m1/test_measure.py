"""Synthetic protocol and orchestration tests. Never launch a program."""

import ctypes
import io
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


def synthetic(mode="warm", expected=100000):
    token = str(uuid4())
    marks = [dict(stage=s, ms=t) for s, t in zip(
        ("main", "window", "first_draw", "first_frame"), (4, 30, 35, 50))]
    app = dict(schema="mdfile-m1-v1", id=token, status="ok", mode=mode,
               startup=dict(origin="process_start", marks=marks), first_frame=1,
               usable=dict(kind="streamed", frame=2, rows=8, ms=70),
               complete=dict(frame=4, rows=expected, ms=220))
    return dict(id=token, app=app, mode=mode, expected=expected, exit=0,
                sample_ms=3001, private_bytes=12345, exe_bytes=300, sha256="a"*64,
                fixture="synthetic", boot=str(uuid4()))


class Series(unittest.TestCase):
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
            (("app", "startup", "origin"), "main"),
            (("app", "complete", "rows"), 99999),
            (("app", "usable", "ms"), float("nan")),
            (("app", "usable", "frame"), 4),
            (("sample_ms",), 3101), (("private_bytes",), True),
        ]:
            row = synthetic()
            obj = row
            for key in keys[:-1]:
                obj = obj[key]
            obj[keys[-1]] = bad
            with self.subTest(keys=keys), self.assertRaises(ValueError):
                validate(row, "warm", 100000)

    def test_scroll(self):
        rows = [synthetic("scroll") for _ in range(5)]
        for row in rows:
            row["boot"] = rows[0]["boot"]
            row["app"]["scroll"] = dict(start_ms=1000, end_ms=4000, moved_frames=99,
                                        attempts_ms=[8]*95 + [9]*4 + [None])
        rows[0]["app"]["scroll"]["attempts_ms"][0] = 8.001
        result = summarize(rows, "scroll", 100000)
        self.assertEqual(result["lowest_percent"], 94)
        self.assertEqual(result["passing_runs"], 4)
        rows[0]["app"]["scroll"]["end_ms"] -= 1
        with self.assertRaises(ValueError):
            summarize(rows, "scroll", 100000)

    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        out = Path(temp.name)
        self.args = SimpleNamespace(exe=out / "mdfile.exe", fixture=out.parent / "unused",
                                    mode="after-reboot", expected=1000, out=out)
        self.args.exe.write_bytes(b"synthetic")

    @patch("measure.subprocess.Popen")
    @patch("measure.windows_sample.sample")
    @patch("measure.windows_sample.boot_id")
    def test_manual_boot(self, boot, sample, popen):
        if measure.os.name != "nt":
            self.skipTest("Windows path validation")
        args = self.args
        sample.return_value = dict(sample_ms=3002, private_bytes=4321)

        def fake_child(*argv, cwd, **kwargs):
            request = load(cwd / "request.json")
            app = synthetic(args.mode, args.expected)["app"]
            app["id"] = request["id"]
            measure.write(cwd / "result.json", app)
            return Mock(pid=123, **{"wait.return_value": 0, "poll.return_value": 0})

        popen.side_effect = fake_child
        series = args.out / "after-reboot-1000"
        with redirect_stdout(io.StringIO()):
            for _ in range(5):
                boot.return_value = str(uuid4())
                measure.collect(args, series)
            measure.report(args, series)
        args.expected = 100000
        with self.assertRaises(FileExistsError):
            measure.collect(args, args.out / "after-reboot-100000")
        self.assertEqual(popen.call_count, 5)
        rows = measure.records(series)
        rows[0]["boot"] = rows[1]["boot"]
        with self.assertRaises(ValueError):
            summarize(rows, args.mode, 1000)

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
            measure.launch(args.out / "run-1", args, str(uuid4()))
        child.kill.assert_called_once()
        self.assertEqual(measure.records(args.out), [])
        self.assertTrue((args.out / "run-1/rejected.json").exists())

    @unittest.skipUnless(measure.os.name == "nt", "Windows API mock")
    @patch("measure.windows_sample.time.sleep")
    @patch("measure.windows_sample.c.WinDLL")
    def test_private_commit(self, dll, sleep):
        kernel = dll.return_value
        kernel.OpenProcess.return_value = 55
        clock = iter([500, 3001, 3002])

        def timestamp(ptr):
            ctypes.cast(ptr, ctypes.POINTER(ctypes.c_uint64))[0] = next(clock) * 10000

        def memory(handle, ptr, size):
            counters = ctypes.cast(ptr, ctypes.POINTER(measure.windows_sample.Counters)).contents
            counters.WorkingSetSize = 777
            counters.PrivateUsage = 888
            return True

        kernel.GetSystemTimePreciseAsFileTime.side_effect = timestamp
        kernel.K32GetProcessMemoryInfo.side_effect = memory
        child = Mock(pid=123, **{"poll.return_value": None})
        self.assertEqual(measure.windows_sample.sample(child),
                         dict(sample_ms=3002, private_bytes=888))
        sleep.assert_called_once_with(2.5)
        kernel.CloseHandle.assert_called_once()


if __name__ == "__main__":
    unittest.main()
