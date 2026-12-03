"""Tests of the GM-738 job guards (docs/design/GM-738-absent-negatives.md section 3, D3, S0
and S3): budget.py's gm738 ledger (its own runs only, $7.50 cap, $9.00 hard stop),
make_jobs.py's S0 refusal for route jabs, and run_measure.sh's install_jobs (TOMLs stay
staged until the budget check passes). stdlib only; install_jobs runs under bash with a
stand-in for the budget check.

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm738_jobs.py'
"""

import contextlib
import datetime
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import budget as B  # noqa: E402
import make_jobs as MJ  # noqa: E402

CFG = {"max_attempts": 5, "root_volume_gb": 100, "ebs_gp3_usd_gb_month": 0.073}
RATE = 0.70  # + EBS 0.01/h: a 95-minute job (+ 5 x 5 boot) is 2 h, $1.42
RUN_MEASURE = HERE.parent / "gm738" / "run_measure.sh"


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.runs = self.root / "runs"
        self.runs.mkdir()


class Ledger(Case):
    def job(self, name, minutes=95):
        p = self.root / f"{name}.toml"
        p.write_text(f'name = "{name}"\nmax_minutes = {minutes}\nmax_minutes_scope = "job"\n')
        return p

    def spend(self, run, usd, start="2026-11-02T10:00:00Z"):
        d = self.runs / run
        d.mkdir()
        (d / "cost.json").write_text(json.dumps({"totalUsd": usd, "attempts": [{"start": start}]}))

    def check(self, name):
        return B.check(self.job(name), self.runs, RATE, CFG,
                       now=datetime.datetime(2026, 11, 20, tzinfo=datetime.timezone.utc))

    def test_gm738_ledger_excludes_gm730_runs_and_the_reverse(self):
        self.spend("gm730-jina-final-1", 7.00)
        self.spend("gm738-jabs-grid-1", 3.00)
        problems, info = self.check("gm738-jabs-final")
        self.assertEqual(problems, [])
        self.assertEqual((info["ledger"], info["spentTotal"]), ("gm738", 3.00))
        _, info730 = self.check("gm730-jina-final")
        self.assertEqual((info730["ledger"], info730["spentTotal"]), ("gm730", 7.00))
        self.assertEqual(B.spent(self.runs, "gm738")[0], {"jabs": 3.00})

    def test_cap_is_seven_fifty_including_the_jobs_worst_case(self):
        self.spend("gm738-jabs-grid-1", 6.08)
        problems, info = self.check("gm738-jabs-final")
        self.assertAlmostEqual(info["worstUsd"], 1.42)
        self.assertEqual(problems, [])
        self.spend("gm738-jabs-grid-2", 0.02)
        problems, info = self.check("gm738-jabs-final")
        self.assertEqual(len(problems), 1)
        self.assertIn("cap $7.50", problems[0])

    def test_hard_stop_at_nine_dollars_refuses_even_a_free_job(self):
        self.spend("gm738-jabs-grid-1", 9.00)
        problems, info = B.check(self.job("gm738-jabs-final", minutes=0), self.runs, 0.0,
                                 dict(CFG, root_volume_gb=0), now=datetime.datetime(2026, 11, 20))
        self.assertEqual(info["worstUsd"], 0.0)
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [False, False])  # the ledger rules; the month rules follow
        self.assertTrue(any("$9.00" in p for p in problems))
        self.spend("gm738-jabs-grid-2", -0.01)
        problems, info = B.check(self.job("gm738-jabs-final", minutes=0), self.runs, 0.0,
                                 dict(CFG, root_volume_gb=0), now=datetime.datetime(2026, 11, 20))
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [False, True])  # the ledger rules; the month rules follow

    def test_main_exits_refused_at_the_cap(self):
        self.spend("gm738-jabs-grid-1", 7.00)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = B.main(["check", "--job", str(self.job("gm738-jabs-final")), "--runs", str(self.runs),
                           "--usd-per-hour", str(RATE)])
        self.assertEqual(code, B.REFUSED)
        self.assertIn("REFUSED", out.getvalue())

    def test_other_names_are_refused(self):
        for name in ("gm738-jina-final", "gm730-jabs-grid", "gm739-jabs-grid"):
            with self.assertRaises(SystemExit):
                B.ledger_of(name)

    def test_month_total_counts_every_ledger_of_the_month_by_first_attempt(self):
        self.spend("gm730-jina-final-1", 2.0, "2026-11-01T00:10:00Z")
        self.spend("gm738-jabs-grid-1", 3.0, "2026-11-19T00:00:00Z")
        self.spend("gm730-rr-grid-1", 5.0, "2026-10-31T23:59:00Z")
        (self.runs / "gm738-jabs-final-1").mkdir()
        total, month, unknown = B.month_total(self.runs, datetime.datetime(2026, 11, 20))
        self.assertEqual((total, month, unknown), (5.0, "2026-11", ["gm738-jabs-final-1"]))


class S0(Case):
    def main(self, *extra):
        with contextlib.redirect_stdout(io.StringIO()):
            return MJ.main(["grid", "--route", "jabs", "--out-dir", str(self.root / "jobs")] + list(extra))

    def s0(self, obj):
        p = self.root / "s0.json"
        p.write_text(obj if isinstance(obj, str) else json.dumps(obj))
        return p

    def assert_refused(self, *extra):
        with self.assertRaises(SystemExit) as cm:
            self.main(*extra)
        self.assertIn("STOP S0", str(cm.exception.code))
        self.assertFalse((self.root / "jobs").exists() and any((self.root / "jobs").iterdir()))

    def test_route_jabs_without_s0_writes_no_job(self):
        self.assert_refused()

    def test_an_unreadable_or_failing_s0_writes_no_job(self):
        self.assert_refused("--s0", str(self.root / "missing.json"))
        self.assert_refused("--s0", str(self.s0("{not json")))
        self.assert_refused("--s0", str(self.s0({"pass": False, "point": 0.2, "wilsonUpper": 0.3})))
        self.assert_refused("--s0", str(self.s0({"pass": "true"})))

    def test_final_needs_s0_too(self):
        with self.assertRaises(SystemExit) as cm, contextlib.redirect_stdout(io.StringIO()):
            MJ.main(["final", "--route", "jabs", "--final", str(self.root / "fc.json"),
                     "--out-dir", str(self.root / "jobs")])
        self.assertIn("STOP S0", str(cm.exception.code))

    def test_a_passing_s0_writes_the_gm738_job(self):
        self.main("--s0", str(self.s0({"pass": True, "point": 0.0})))
        self.assertEqual([p.name for p in (self.root / "jobs").iterdir()], ["gm738-jabs-grid.toml"])


class InstallJobs(Case):
    """run_measure.sh install_jobs: staged TOMLs reach $JOBS only after the budget check exits 0."""

    def install(self, budget_exit):
        stg = self.root / "stg"
        stg.mkdir()
        (stg / "gm738-jabs-grid.toml").write_text('name = "gm738-jabs-grid"\n')
        (stg / "gm738-jabs-grid-g6e.toml").write_text('name = "gm738-jabs-grid-g6e"\n')
        fake = self.root / "py"
        fake.write_text(f"#!/bin/sh\necho \"budget $*\"\nexit {budget_exit}\n")
        fake.chmod(0o755)
        jobs, summ = self.root / "jobs", self.root / "summary.txt"
        script = ('summary() { echo "$*" >> "$SUMMARY"; }\n'
                  'eval "$(sed -n "/^install_jobs()/,/^}/p" "$RUN_MEASURE")"\n'
                  'install_jobs "$STG" gm738-jabs-grid.toml "$LOG"\n')
        env = {"PATH": "/usr/bin:/bin", "PY": str(fake), "G730": str(HERE), "JOBS": str(jobs), "SUMMARY": str(summ),
               "RUN_MEASURE": str(RUN_MEASURE), "STG": str(stg), "LOG": str(self.root / "log")}
        r = subprocess.run(["bash", "-e", "-c", script], env=env, capture_output=True, text=True, timeout=60)
        return r, jobs, summ.read_text() if summ.exists() else "", (stg / "budget.txt").read_text()

    def test_a_refused_budget_installs_nothing(self):
        r, jobs, summ, budget = self.install(3)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(jobs.exists() and any(jobs.iterdir()))
        self.assertIn("REFUSED", summ)
        self.assertIn(f"check --job {self.root / 'stg' / 'gm738-jabs-grid.toml'}", budget)

    def test_a_passing_budget_installs_every_staged_toml(self):
        r, jobs, summ, _ = self.install(0)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(sorted(p.name for p in jobs.iterdir()), ["gm738-jabs-grid-g6e.toml", "gm738-jabs-grid.toml"])
        self.assertIn("ok", summ)


if __name__ == "__main__":
    unittest.main()
