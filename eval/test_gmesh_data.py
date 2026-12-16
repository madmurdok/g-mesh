"""Tests of gmesh_data.py (the data root, per-dataset overrides, `$GMESH_DATA` expansion and
its inverse), the form of every committed job TOML local_root and config.toml local_runs,
and the data-root defaults of the shell scripts under eval/. stdlib only; never reads the
real data directory.

Run: python -m unittest discover -s eval -p 'test_gmesh_data.py'
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gmesh_data as GD  # noqa: E402

# Variables that would leak the caller's layout into a test.
DATA_VARS = ("GMESH_DATA", "GM436_DATA", "GM456_DATA", "GM703_DATA", "GM730_DATA", "GM736_DATA")


class Isolated(unittest.TestCase):
    """A tmp home and a tmp data root (outside the home); no *_DATA variable set."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name).resolve()
        self.home = self.tmp / "home"
        self.data = self.tmp / "data"
        self.home.mkdir()
        self.data.mkdir()
        env = {k: v for k, v in os.environ.items() if k not in DATA_VARS}
        env.update(HOME=str(self.home), USERPROFILE=str(self.home), GMESH_DATA=str(self.data))
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)


class Root(Isolated):
    def test_gmesh_data_when_set(self):
        self.assertEqual(GD.root(), self.data)

    def test_default_when_unset_or_empty(self):
        want = (self.home / "Projects" / "ClaudeProjects" / ".data" / "g-mesh" / "g-mesh-data").resolve()
        del os.environ["GMESH_DATA"]
        self.assertEqual(GD.root(), want)
        os.environ["GMESH_DATA"] = ""
        self.assertEqual(GD.root(), want)

    def test_a_leading_tilde_is_the_home(self):
        os.environ["GMESH_DATA"] = "~/d"
        self.assertEqual(GD.root(), self.home / "d")

    def test_a_relative_value_resolves_against_the_cwd(self):
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(self.tmp)
        os.environ["GMESH_DATA"] = "rel"
        self.assertTrue(GD.root().is_absolute())
        self.assertEqual(GD.root(), self.tmp / "rel")


class Subdir(Isolated):
    def test_root_name_without_an_override(self):
        self.assertEqual(GD.subdir("gm730", "GM730_DATA"), self.data / "gm730")
        self.assertEqual(GD.subdir("gm730"), self.data / "gm730")

    def test_the_dataset_variable_wins_over_the_root(self):
        os.environ["GM730_DATA"] = str(self.tmp / "elsewhere")
        self.assertEqual(GD.subdir("gm730", "GM730_DATA"), self.tmp / "elsewhere")
        os.environ["GM730_DATA"] = "~/g"
        self.assertEqual(GD.subdir("gm730", "GM730_DATA"), self.home / "g")

    def test_an_empty_dataset_variable_falls_back_to_the_root(self):
        os.environ["GM730_DATA"] = ""
        self.assertEqual(GD.subdir("gm730", "GM730_DATA"), self.data / "gm730")


class Expand(Isolated):
    def test_both_placeholder_spellings_alone_or_followed_by_a_slash(self):
        for ph in ("$GMESH_DATA", "${GMESH_DATA}"):
            with self.subTest(ph=ph):
                self.assertEqual(GD.expand(ph), self.data)
                self.assertEqual(GD.expand(ph + "/"), self.data)
                self.assertEqual(GD.expand(ph + "/gm730/windows"), self.data / "gm730" / "windows")

    def test_a_longer_variable_name_is_not_the_placeholder(self):
        for s in ("$GMESH_DATAX/a", "${GMESH_DATA}X/a", "x/$GMESH_DATA/a"):
            with self.subTest(s=s):
                self.assertEqual(GD.expand(s), Path(s))

    def test_tilde_and_absolute_paths(self):
        self.assertEqual(GD.expand("~/x/y"), self.home / "x" / "y")
        self.assertEqual(GD.expand(str(self.tmp / "abs")), self.tmp / "abs")


class Collapse(Isolated):
    def test_under_the_root_under_the_home_and_elsewhere(self):
        self.assertEqual(GD.collapse(self.data), "$GMESH_DATA")
        self.assertEqual(GD.collapse(self.data / "gm730" / "hf"), "$GMESH_DATA/gm730/hf")
        self.assertEqual(GD.collapse(self.home / "a" / "b"), "~/a/b")
        self.assertEqual(GD.collapse(self.tmp / "other"), str(self.tmp / "other"))

    def test_a_root_inside_the_home_is_written_as_the_placeholder(self):
        os.environ["GMESH_DATA"] = "~/d"
        self.assertEqual(GD.collapse(self.home / "d" / "x"), "$GMESH_DATA/x")

    def test_expand_inverts_collapse(self):
        paths = [self.data, self.data / "gm456", self.home / "a", self.tmp / "other" / "x"]
        for p in paths:
            with self.subTest(p=p):
                self.assertEqual(GD.expand(GD.collapse(p)), p.resolve())

    def test_expand_inverts_collapse_with_a_relative_root(self):
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(self.tmp)
        os.environ["GMESH_DATA"] = "data"
        p = self.data / "gm730" / "teacher"
        self.assertEqual(GD.collapse(p), "$GMESH_DATA/gm730/teacher")
        self.assertEqual(GD.expand(GD.collapse(p)), p)


class CommittedTomls(unittest.TestCase):
    """The form of the committed paths, not their existence (no data dir on CI)."""

    def test_job_local_roots_and_config_local_runs_are_under_the_placeholder(self):
        gpu = HERE / "gpu"
        found = []
        for job in sorted((gpu / "jobs").glob("*.toml")):
            for ds in tomllib.loads(job.read_text()).get("data", []):
                found.append((job.name, ds["local_root"]))
        found.append(("config.toml", tomllib.loads((gpu / "config.toml").read_text())["local_runs"]))
        self.assertGreater(len(found), 1)
        for name, p in found:
            with self.subTest(file=name):
                self.assertTrue(p == "$GMESH_DATA" or p.startswith("$GMESH_DATA/"), p)


SCRIPTS = ["embedding/gm703/measure.sh", "embedding/gm736/measure.sh", "training/gm436/run_measure.sh",
           "training/gm730/run_measure.sh", "training/run_pipeline.sh", "training/setup_work.sh"]
ASSIGN = re.compile(r"^(GMESH_DATA|GM\d+_DATA|data)=")


def default_lines(script):
    """The script's data-root assignment lines, in order."""
    return [line for line in (HERE / script).read_text().splitlines() if ASSIGN.match(line)]


def subdir_of(var):
    """The root subdirectory a script's variable defaults to (`data` is the GM-456 set)."""
    return "gm456" if var == "data" else var.split("_")[0].lower()


@unittest.skipUnless(shutil.which("bash") and os.name == "posix", "needs a POSIX bash")
class ShellDefaults(Isolated):
    """Each script's assignment block run alone under `set -u`; one bash per script and case."""

    def run_block(self, script, env):
        lines = default_lines(script)
        names = [ASSIGN.match(line).group(1) for line in lines]
        echo = "".join(f'printf "%s=%s\\n" {n} "${n}"\n' for n in dict.fromkeys(names))
        out = subprocess.run(["bash", "-c", "set -eu\n" + "\n".join(lines) + "\n" + echo],
                             env=env, capture_output=True, text=True, check=True).stdout
        return dict(line.split("=", 1) for line in out.splitlines())

    def env(self, **kw):
        e = {k: v for k, v in os.environ.items() if k not in DATA_VARS}
        e.update(kw)
        return e

    def test_every_script_has_a_data_root_block(self):
        for script in SCRIPTS:
            with self.subTest(script=script):
                names = [ASSIGN.match(line).group(1) for line in default_lines(script)]
                self.assertEqual(names[:2], ["GMESH_DATA", "GMESH_DATA"])
                self.assertGreater(len(names), 2)

    def test_default_root_is_the_python_default(self):
        want = os.path.expanduser(GD.DEFAULT)
        self.assertTrue(want.startswith(str(self.home)))
        for script in SCRIPTS:
            with self.subTest(script=script):
                got = self.run_block(script, self.env())
                self.assertEqual(got.pop("GMESH_DATA"), want)
                for var, value in got.items():
                    self.assertEqual(value, f"{want}/{subdir_of(var)}", var)

    def test_a_leading_tilde_expands_and_one_elsewhere_is_kept(self):
        for root, want in (("~/r", f"{self.home}/r"), ("/x/~y", "/x/~y")):
            for script in SCRIPTS:
                with self.subTest(script=script, root=root):
                    got = self.run_block(script, self.env(GMESH_DATA=root))
                    self.assertEqual(got.pop("GMESH_DATA"), want)
                    for var, value in got.items():
                        self.assertEqual(value, f"{want}/{subdir_of(var)}", var)

    def test_the_dataset_variables_win(self):
        over = {v: f"/o/{v.split('_')[0].lower()}" for v in DATA_VARS[1:]}
        for script in SCRIPTS:
            with self.subTest(script=script):
                got = self.run_block(script, self.env(GMESH_DATA="/r", **over))
                self.assertEqual(got.pop("GMESH_DATA"), "/r")
                for var, value in got.items():
                    self.assertEqual(value, f"/o/{subdir_of(var)}", var)


EVAL_SCRIPTS = ["embedding/gm703/measure.sh", "embedding/gm736/measure.sh", "training/gm436/run_measure.sh",
                "training/gm730/run_measure.sh", "training/gm737/run_measure.sh", "training/gm738/run_measure.sh"]
EVAL_SITES = {"embedding/gm703/parity.py": 'WORK = gmesh_data.eval_root() / "v2/work"',
              "training/gm436/hier_headroom.py": 'default=str(gmesh_data.eval_root() / "v2/work")',
              "training/gm730/export.py": 'gmesh_data.eval_root() / "v2/work/models/jina-v2-base-code-int8/model.onnx"'}
EVAL_ENV_VARS = ("GMESH_EVAL_DATA", "EVAL_DATA")


class EvalRoot(Isolated):
    def setUp(self):
        super().setUp()
        os.environ.pop("GMESH_EVAL_DATA", None)
        self.default = (self.home / "Projects" / "ClaudeProjects" / ".data" / "g-mesh" / "g-mesh-eval-data").resolve()

    def test_gmesh_eval_data_when_set(self):
        os.environ["GMESH_EVAL_DATA"] = str(self.data)
        self.assertEqual(GD.eval_root(), self.data)

    def test_default_when_unset(self):
        self.assertEqual(GD.eval_root(), self.default)

    def test_default_when_empty(self):
        os.environ["GMESH_EVAL_DATA"] = ""
        self.assertEqual(GD.eval_root(), self.default)

    def test_a_leading_tilde_is_the_home(self):
        os.environ["GMESH_EVAL_DATA"] = "~/e"
        self.assertEqual(GD.eval_root(), self.home / "e")

    def test_symlinks_are_resolved(self):
        link = self.tmp / "link"
        link.symlink_to(self.data)
        os.environ["GMESH_EVAL_DATA"] = str(link)
        self.assertEqual(GD.eval_root(), self.data)


@unittest.skipUnless(shutil.which("bash") and os.name == "posix", "needs a POSIX bash")
class EvalShellDefaults(Isolated):
    """Each script's EVAL_DATA assignment run alone under `set -u`."""

    def eval_data(self, script, **kw):
        lines = [l for l in (HERE / script).read_text().splitlines() if l.startswith("EVAL_DATA=")]
        self.assertEqual(len(lines), 2, script)
        env = {k: v for k, v in os.environ.items() if k not in DATA_VARS + EVAL_ENV_VARS}
        env.update(kw)
        return subprocess.run(["bash", "-c", "set -eu\n" + "\n".join(lines) + '\nprintf "%s" "$EVAL_DATA"'],
                              env=env, capture_output=True, text=True, check=True).stdout

    def test_default_is_the_python_default_under_v2(self):
        want = os.path.expanduser(GD.EVAL_DEFAULT) + "/v2"
        self.assertTrue(want.startswith(str(self.home)))
        for script in EVAL_SCRIPTS:
            with self.subTest(script=script):
                self.assertEqual(self.eval_data(script), want)

    def test_gmesh_eval_data_gets_v2_appended(self):
        for script in EVAL_SCRIPTS:
            with self.subTest(script=script):
                self.assertEqual(self.eval_data(script, GMESH_EVAL_DATA="/e"), "/e/v2")

    def test_a_leading_tilde_expands(self):
        for script in EVAL_SCRIPTS:
            with self.subTest(script=script):
                self.assertEqual(self.eval_data(script, EVAL_DATA="~/x"), f"{self.home}/x")
                self.assertEqual(self.eval_data(script, GMESH_EVAL_DATA="~/e"), f"{self.home}/e/v2")

    def test_eval_data_wins_over_everything(self):
        for script in EVAL_SCRIPTS:
            with self.subTest(script=script):
                self.assertEqual(self.eval_data(script, EVAL_DATA="/x", GMESH_EVAL_DATA="/e"), "/x")


class EvalLiveDefaults(unittest.TestCase):
    def test_python_sites_use_eval_root(self):
        for rel, snippet in EVAL_SITES.items():
            with self.subTest(site=rel):
                self.assertIn(snippet, (HERE / rel).read_text())

    def test_no_live_old_eval_data_default_under_eval(self):
        old = re.compile(r"ClaudeProjects/g-mesh-eval-data")
        hits = []
        for p in HERE.rglob("*"):
            rel = p.relative_to(HERE).parts
            if not p.is_file() or "docs" in rel or "__pycache__" in rel or p == Path(__file__).resolve():
                continue
            try:
                text = p.read_text()
            except UnicodeDecodeError:
                continue
            if old.search(text):
                hits.append(str(p.relative_to(HERE)))
        self.assertEqual(hits, [])


if __name__ == "__main__":
    unittest.main()
