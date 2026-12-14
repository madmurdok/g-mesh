"""Tests of make_jobs.py's data sets: each local_root is written under the data root as
`$GMESH_DATA/...`, a per-dataset override shows up as its own path, and `write` warns on
stderr about a local_root that is not a directory here while still writing the TOML.
stdlib only; a tmp home and data root, never the real data directory.

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm730_make_jobs.py'
"""

import contextlib
import io
import os
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import make_jobs as MJ  # noqa: E402

DATA_VARS = ("GMESH_DATA", "GM436_DATA", "GM456_DATA", "GM703_DATA", "GM730_DATA", "GM736_DATA")


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name).resolve()
        self.home = self.tmp / "home"
        self.data = self.tmp / "data"
        self.home.mkdir()
        env = {k: v for k, v in os.environ.items() if k not in DATA_VARS}
        env.update(HOME=str(self.home), USERPROFILE=str(self.home), GMESH_DATA=str(self.data))
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)

    @staticmethod
    def roots(job, route):
        return {ds["name"]: ds["local_root"] for ds in MJ.data_sets(job, route)}


class LocalRoots(Case):
    def test_without_an_override_every_root_is_under_the_placeholder(self):
        hf = f"gm730-hf-{MJ.SNAPSHOT['jina']}"
        self.assertEqual(self.roots("jina-grid", "jina"), {
            "gm730-windows": "$GMESH_DATA/gm730/windows",
            "gm456-v0.4-full-gm730": "$GMESH_DATA/gm456",
            "gm730-teacher": "$GMESH_DATA/gm730/teacher",
            hf: "$GMESH_DATA/gm730/hf",
        })
        teacher = self.roots("rr-teacher", "rr")
        self.assertEqual(teacher["gm730-ct-pairs"], "$GMESH_DATA/gm730/ct")
        self.assertTrue(all(r.startswith("$GMESH_DATA/") for r in teacher.values()), teacher)

    def test_a_gm456_override_outside_the_root_is_written_absolute(self):
        other = self.tmp / "elsewhere" / "gm456"
        os.environ["GM456_DATA"] = str(other)
        roots = self.roots("gte-grid", "gte")
        self.assertEqual(roots["gm456-v0.4-full-gm730"], str(other))
        self.assertTrue(Path(roots["gm456-v0.4-full-gm730"]).is_absolute())
        self.assertEqual(roots["gm730-windows"], "$GMESH_DATA/gm730/windows")

    def test_a_gm730_override_under_the_home_is_written_with_a_tilde(self):
        os.environ["GM730_DATA"] = str(self.home / "g730")
        roots = self.roots("gte-grid", "gte")
        self.assertEqual(roots["gm730-windows"], "~/g730/windows")
        self.assertEqual(roots["gm730-teacher"], "~/g730/teacher")
        self.assertEqual(roots[f"gm730-hf-{MJ.SNAPSHOT['gte']}"], "~/g730/hf")
        self.assertEqual(roots["gm456-v0.4-full-gm730"], "$GMESH_DATA/gm456")


class Write(Case):
    def write(self):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            path = MJ.write("rr-teacher", MJ.teacher_job(), self.tmp / "jobs")
        return path, out.getvalue(), err.getvalue()

    def test_a_missing_local_root_warns_on_stderr_and_the_toml_is_still_written(self):
        path, out, err = self.write()
        self.assertTrue(path.is_file())
        names = [ds["name"] for ds in tomllib.loads(path.read_text())["data"]]
        self.assertEqual(len(names), 3)
        self.assertIn(str(path), out)
        self.assertNotIn("warning", out)
        warnings = [line for line in err.splitlines() if line.startswith("warning: ")]
        self.assertEqual(len(warnings), len(names), err)
        for name in names:
            self.assertTrue(any(w.startswith(f"warning: {name}: local_root $GMESH_DATA/") for w in warnings), err)

    def test_no_warning_when_every_local_root_is_a_directory(self):
        for sub in ("windows", "ct", "hf"):
            (self.data / "gm730" / sub).mkdir(parents=True)
        path, _, err = self.write()
        self.assertTrue(path.is_file())
        self.assertEqual(err, "")


if __name__ == "__main__":
    unittest.main()
