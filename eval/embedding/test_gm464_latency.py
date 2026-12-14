"""Tests for gm464_latency.py: the `run` entry exits non-zero when any arm errors,
after writing every arm's record.

Run: python3 -I eval/embedding/test_gm464_latency.py
"""

import importlib.util
import json
import os
import re
import runpy
import subprocess
import sys
import tempfile
import time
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

VARIANT_RS = HERE.parent.parent / "core" / "src" / "embedding" / "variant.rs"


def load_driver():
    spec = importlib.util.spec_from_file_location("gm464_latency_under_test", DRIVER)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def outcome(kind):
    return json.dumps({"outcome": kind})


class CheckConfigTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_driver()
        # the version strings the Rust unit test pins for each variant
        rs = VARIANT_RS.read_text()
        cls.jina = re.search(r'EmbedVariant::Jina\.embedding_version\(\), "([^"]+)"', rs).group(1)
        cls.cre = re.search(r'EmbedVariant::Cre\.embedding_version\(\), "([^"]+)"', rs).group(1)

    def test_driver_versions_match_variant_rs(self):
        self.assertEqual(self.mod.EMBED_VERSIONS, {"jina": self.jina, "cre": self.cre})

    def test_off_arm_with_loaded_outcome_raises(self):
        with self.assertRaises(RuntimeError):
            self.mod.check_config("off", [outcome("loaded")], {})

    def test_rerank_arm_with_off_or_missing_outcome_raises(self):
        with self.assertRaises(RuntimeError):
            self.mod.check_config("t4", [outcome("off")], {})
        with self.assertRaises(RuntimeError):
            self.mod.check_config("t4", [], {})

    def test_cre_arm_with_jina_or_mixed_versions_raises(self):
        with self.assertRaises(RuntimeError):
            self.mod.check_config("cre", [outcome("loaded")], {self.jina: 5})
        with self.assertRaises(RuntimeError):
            self.mod.check_config("cre", [outcome("loaded")], {self.cre: 3, self.jina: 2})
        with self.assertRaises(RuntimeError):
            self.mod.check_config("cre", [outcome("loaded")], {})

    def test_matching_configurations_pass(self):
        self.mod.check_config("off", [outcome("off")], {})
        self.mod.check_config("t4", [outcome("loaded")], {})
        self.mod.check_config("jina", [outcome("loaded")], {self.jina: 5})
        self.mod.check_config("cre", [outcome("loaded")], {self.cre: 5})
        self.mod.check_config("cre-off", [outcome("off")], {self.cre: 5})


class FakeShim:
    def __init__(self, *a, **k):
        pass

    def request(self, method, params):
        return {"result": {}}

    notify = lambda self, *a, **k: None
    call = request
    close = lambda self: None


class FallbackEndToEndTest(unittest.TestCase):
    """An arm whose daemon fell back (rerank outcome `off` on a rerank arm) errors the run."""

    def test_fallback_arm_exits_one_and_other_arm_is_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            state = tmp / "state"
            state.mkdir()
            (state / "daemon.pid").write_text("123")
            (state / "index.phase").write_text("ready")
            env = {"OUT": str(tmp / "out"), "ARMS": "t4 t1", "PROGRESS": str(tmp / "p.txt")}
            with mock.patch.dict(os.environ, env):
                mod = load_driver()
                kinds = {"t4": "off", "t1": "loaded"}  # t4 reports a fallback

                def run(cmd, **kw):
                    arm, label = cmd[-2], cmd[-1]
                    (state / "rerank.outcome").write_text(outcome(kinds[arm]))
                    try:
                        rec = mod.run_arm(arm, label)
                    except RuntimeError as e:
                        return SimpleNamespace(returncode=1, stdout="", stderr=str(e))
                    return SimpleNamespace(returncode=0, stdout=json.dumps(rec) + "\n", stderr="")

                patches = [
                    mock.patch.object(mod, "queries", lambda: ["q1", "q2"]),
                    mock.patch.object(mod, "state_dirs", lambda: [state]),
                    mock.patch.object(mod, "stop_daemon", lambda b, e: ([], [])),
                    mock.patch.object(mod, "Shim", FakeShim),
                    mock.patch.object(mod, "timed", lambda shim, q: (time.sleep(0.02), (1.0, {}))[1]),
                    mock.patch.object(mod, "gate", lambda: {"gate": "open", "waited_s": 0}),
                    mock.patch.object(mod, "cpu_seconds", lambda pid: 1.0),
                    mock.patch.object(mod, "rss_kb", lambda pid: 1),
                    mock.patch.object(mod, "PASSES", 1),
                    mock.patch.object(mod, "uptime", lambda: "up"),
                    mock.patch.object(mod, "therm", lambda: "n"),
                    mock.patch.object(mod, "load1", lambda: 0.5),
                ]
                for p in patches:
                    p.start()
                try:
                    with mock.patch.object(sys, "argv", [str(DRIVER), "run"]), \
                            mock.patch.object(subprocess, "run", run), \
                            mock.patch.object(mod.subprocess, "run", run):
                        with self.assertRaises(SystemExit) as cm:
                            runpy.run_path(str(DRIVER), run_name="__main__")
                finally:
                    mock.patch.stopall()
            self.assertEqual(cm.exception.code, 1)
            recs = [json.loads(l) for l in (tmp / "out" / "arms.jsonl").read_text().splitlines()]
            self.assertEqual([("error" in r) for r in recs], [True, False])
            self.assertIn("rerank outcome", recs[0]["error"])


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
