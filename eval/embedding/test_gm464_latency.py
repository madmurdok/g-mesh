"""Tests for gm464_latency.py: the `run` entry exits non-zero when any arm errors,
after writing every arm's record.

Run: python3 -I eval/embedding/test_gm464_latency.py
"""

import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
DRIVER = HERE / "gm464_latency.py"

OK_REC = {
    "arm": "t4", "label": "t4#1", "samples_ms": [10.0, 20.0, 30.0], "first_ms": 50.0,
    "reordered_pages": 1, "daemon_cpu_s": 1.0, "timed_wall_s": 2.0, "gate": "ok",
    "load_start": 1.0, "load_end": 1.0, "therm_start": "n", "therm_end": "n",
    "uptime_start": "u0", "uptime_end": "u1",
}


def fake_run(fail_arms):
    """Stands in for the subprocess that runs one arm; no daemon, model or network."""
    def run(cmd, **kw):
        arm, label = cmd[-2], cmd[-1]
        if arm in fail_arms:
            return SimpleNamespace(returncode=1, stdout="", stderr="boom\nreal 0.10\nuser 0.01\nsys 0.01\n")
        rec = dict(OK_REC, arm=arm, label=label)
        return SimpleNamespace(returncode=0, stdout=json.dumps(rec) + "\n",
                               stderr="real 1.00\nuser 0.50\nsys 0.10\n")
    return run


class RunExitTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = Path(self.tmp.name) / "out"
        env = {"OUT": str(self.out), "ARMS": "t4 t1", "PROGRESS": str(Path(self.tmp.name) / "progress.txt")}
        p = mock.patch.dict(os.environ, env)
        p.start()
        self.addCleanup(p.stop)

    def run_entry(self, fail_arms):
        argv = [str(DRIVER), "run"]
        with mock.patch.object(sys, "argv", argv), \
                mock.patch.object(subprocess, "run", fake_run(fail_arms)):
            try:
                runpy.run_path(str(DRIVER), run_name="__main__")
            except SystemExit as e:
                return e.code
        return 0

    def records(self):
        return [json.loads(l) for l in (self.out / "arms.jsonl").read_text().splitlines()]

    def test_errored_arm_exits_nonzero_and_keeps_every_record(self):
        code = self.run_entry({"t1"})
        self.assertEqual(code, 1)
        recs = self.records()
        self.assertEqual([r["arm"] for r in recs], ["t4", "t1"])
        self.assertNotIn("error", recs[0])
        self.assertIn("error", recs[1])
        summary = (self.out / "summary.md").read_text()
        self.assertIn("t4#1", summary)
        self.assertIn("ERROR", summary)

    def test_all_arms_succeed_exits_zero(self):
        self.assertEqual(self.run_entry(set()), 0)
        recs = self.records()
        self.assertEqual(len(recs), 2)
        self.assertTrue(all("error" not in r for r in recs))


if __name__ == "__main__":
    unittest.main()
