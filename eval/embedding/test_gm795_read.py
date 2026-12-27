"""Unit tests for the GM-795 GDScript rerank read harness (E1, E3-E6 of the design note, section 7).

Synthetic inputs only: temp dirs, a tiny sqlite frame, fake Rust sources, generated per-query rows.
No network, no corpora, no models. numpy must import.

Run: ~/Projects/ClaudeProjects/.data/g-mesh/GM-795/venv/bin/python -I eval/embedding/test_gm795_read.py
"""

import argparse
import contextlib
import io
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import gm452_paired_bootstrap as PB  # noqa: E402
import gm462_ce_text as T  # noqa: E402
import gm700_rust_pairs as P  # noqa: E402
import gm701_floor_or_blend as G  # noqa: E402
import gm795_gdscript_read as D  # noqa: E402

REPO = HERE.parents[1]


def write(path, text):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


# ---- E1: sample_targets --exclude-path -----------------------------------------------------------
class ExcludePath(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        t = Path(cls.tmp.name)
        cls.db = t / "frame.sqlite"
        con = sqlite3.connect(cls.db)
        con.execute("CREATE TABLE nodes (kind, nativeKind, name, qualifiedName, filePath, startLine, endLine, "
                    "signature, docComment, language)")
        cls.checkout = t / "co"
        for fp, name in (("src/a.gd", "alpha"), ("src/b.gd", "beta"), ("addons/x/c.gd", "gamma")):
            write(cls.checkout / fp, f"func {name}():\n\tpass\n")
            con.execute("INSERT INTO nodes VALUES ('Function', 'func', ?, ?, ?, 1, 2, ?, '', 'gdscript')",
                        (name, name, fp, f"func {name}()"))
        con.commit()
        con.close()

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def run_sample(self, name, *extra):
        out = Path(self.tmp.name) / f"{name}.jsonl"
        subprocess.run([sys.executable, "-I", str(HERE / "sample_targets.py"), "--corpus", "c", "--index-db", str(self.db),
                        "--checkout", str(self.checkout), "--language", "gdscript", "--count", "10", "--out", str(out),
                        *extra], check=True, capture_output=True, text=True)
        lines = [json.loads(l) for l in out.read_text().splitlines()]
        return lines[0]["meta"], lines[1:]

    def test_prefix_drops_rows_and_is_recorded(self):
        meta, targets = self.run_sample("excl", "--exclude-path", "addons/")
        self.assertEqual(sorted(t["filePath"] for t in targets), ["src/a.gd", "src/b.gd"])
        self.assertEqual(meta["dropped"]["excluded_path"], 1)
        self.assertEqual(meta["excludePath"], ["addons/"])

    def test_no_flag_output_is_unchanged(self):
        meta, targets = self.run_sample("plain")
        self.assertEqual(len(targets), 3)
        self.assertNotIn("excludePath", meta)
        self.assertNotIn("excluded_path", meta["dropped"])
        self.assertEqual(list(meta["dropped"]), ["not_embeddable", "test_or_fixture", "not_at_pin", "duplicate"])
        # a prefix matching nothing leaves the targets byte-identical to the no-flag run
        _, other = self.run_sample("nomatch", "--exclude-path", "nothing/")
        self.assertEqual(other, targets)


# ---- E3/E4: eval_dir and header_rule reach the loaders ---------------------------------------------
class FakeCorpus:
    def __init__(self):
        self.name, self.atext_by = "c1", {}


class EvalDirParameters(unittest.TestCase):
    def patched(self, rules):
        """Patch the loaders G.setup/P.setup call; record eval_dir and whether build_model_texts ran under the
        pre-4.45 header rule (T._pre_fix)."""
        seen = {}

        def load_corpora(work, eval_dir, st_dir, corpora_dir, k):
            seen["eval_dir"] = Path(eval_dir)
            return [FakeCorpus()]

        def build(cs, work, py, switches):
            seen.setdefault("rules", []).append(T._pre_fix)
            for c in cs:
                c.atext_by[py] = {}

        stack = contextlib.ExitStack()
        B = G.B
        stack.enter_context(mock.patch.object(G.R, "check_shipped_ce", return_value="sha"))
        stack.enter_context(mock.patch.object(B, "load_setup", return_value=("st", "co")))
        stack.enter_context(mock.patch.object(B, "load_corpora", side_effect=load_corpora))
        stack.enter_context(mock.patch.object(B, "build_model_texts", side_effect=build))
        stack.enter_context(mock.patch.object(B, "use_texts"))
        stack.enter_context(mock.patch.object(B, "open_cache"))
        stack.enter_context(mock.patch.object(B, "file_shas"))
        stack.enter_context(mock.patch.object(B, "score_of_for"))
        stack.enter_context(mock.patch.object(B, "skip_flags"))
        stack.enter_context(mock.patch.object(B, "model_need", return_value={}))
        self.addCleanup(stack.close)
        return seen

    def test_gm701_default_eval_dir_is_v2(self):
        seen = self.patched(None)
        G.setup(Path("w"), Path("cache"))
        self.assertEqual(seen["eval_dir"], HERE / "v2")
        self.assertEqual(seen["rules"], [False], "the default builds the product's texts")

    def test_gm701_eval_dir_and_rule_are_honoured(self):
        seen = self.patched(None)
        G.setup(Path("w"), Path("cache"), eval_dir=Path("/x/gd"), header_rule="shipped")
        self.assertEqual(seen["eval_dir"], Path("/x/gd"))
        self.assertEqual(seen["rules"], [True])
        self.assertFalse(T._pre_fix, "the rule must not leak out of setup")

    def test_gm700_default_eval_dir_is_v2_and_old_namespace_works(self):
        seen = self.patched(None)
        P.setup(argparse.Namespace(work=Path("w"), ce="l6", st_runs=None))  # no eval_dir / header_rule attributes
        self.assertEqual(seen["eval_dir"], HERE / "v2")
        self.assertEqual(seen["rules"], [False], "the default builds the product's texts")

    def test_gm700_eval_dir_and_rule_are_honoured(self):
        seen = self.patched(None)
        P.setup(argparse.Namespace(work=Path("w"), ce="qat", st_runs=None, eval_dir=Path("/x/gd"), header_rule="shipped"))
        self.assertEqual(seen["eval_dir"], Path("/x/gd"))
        self.assertEqual(seen["rules"], [True])
        self.assertFalse(T._pre_fix, "the rule must not leak out of setup")

    def test_gm700_cli_takes_eval_dir_and_header_rule(self):
        for mode in ("dump", "import"):
            r = subprocess.run([sys.executable, "-I", str(HERE / "gm700_rust_pairs.py"), mode, "--help"],
                               capture_output=True, text=True)
            self.assertIn("--eval-dir", r.stdout)
            self.assertIn("--header-rule", r.stdout)


# ---- E5: gm452 --langs -------------------------------------------------------------------------------
class Langs(unittest.TestCase):
    def arm(self):
        import numpy as np
        v = np.array([1.0, 1, 1, 1, 1, 1])
        return {"a": ("gdscript", v), "b": ("gdscript", v), "c": ("go", v), "d": ("zig", v)}

    def test_default_keeps_the_four_languages_only(self):
        base = cand = self.arm()
        pr, nb, nc, npair = PB.paired(base, cand)
        self.assertEqual(sorted(pr), ["go"])

    def test_gdscript_rows_kept_with_langs(self):
        base = cand = self.arm()
        pr, *_ = PB.paired(base, cand, ["gdscript"])
        self.assertEqual(list(pr), ["gdscript"])
        self.assertEqual(len(pr["gdscript"][0]), 2)

    def test_main_tabulates_gdscript_and_pooled(self):
        with tempfile.TemporaryDirectory() as d:
            for name, rank1 in (("b.jsonl", True), ("c.jsonl", False)):
                lines = [dict(arm="F4", id=f"q{i}", pop="NL", ho=True, language="gdscript", positive=True,
                              rank1=rank1, below=False) for i in range(6)]
                write(Path(d) / name, "\n".join(json.dumps(l) for l in lines) + "\n")
            argv = ["x", "--base-stack", f"{d}/b.jsonl", "--stack", f"{d}/c.jsonl", "--langs", "gdscript",
                    "--resamples", "50"]
            buf = io.StringIO()
            with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(buf):
                PB.main()
            out = buf.getvalue()
            self.assertIn("| NL | gdscript |", out)
            self.assertIn("| NL | pooled |", out)
            argv = argv[:-4]
            buf = io.StringIO()
            with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(buf):
                PB.main()
            self.assertNotIn("gdscript", buf.getvalue(), "the default langs drop gdscript rows")


# ---- header rule -------------------------------------------------------------------------------------
GD = ["func f():", "\tvar d := {}", "\treturn d"]
RS = ["fn f() {", "    let x = 1;", "}"]
PYS = ["def f():", '    """doc"""', "    return {}"]
SCRIPT = ["@tool", "class_name Enemy", "extends Node2D", "var hp := 3", "func _ready():", "\tpass"]
tok = lambda s: len(s.split())


class HeaderRule(unittest.TestCase):
    """`python` and the default are the product's rule (= release-4.45.0's port, = Rust ce_text);
    `shipped` is the GDScript rule as shipped before 4.45."""

    def test_default_and_python_read_the_gdscript_header_to_the_colon(self):
        self.assertEqual(T.signature_end(GD, 0, 2, "gdscript"), 0)
        self.assertEqual(T.body(GD, 0, 2, "Function", "gdscript", tok), "var d := {}\nreturn d")
        with T.header_rule("python"):
            self.assertEqual(T.signature_end(GD, 0, 2, "gdscript"), 0)
            self.assertEqual(T.body(GD, 0, 2, "Function", "gdscript", tok), "var d := {}\nreturn d")

    def test_shipped_reads_gdscript_with_the_brace_rule(self):
        with T.header_rule("shipped"):
            self.assertEqual(T.signature_end(GD, 0, 2, "gdscript"), 1)
            self.assertEqual(T.body(GD, 0, 2, "Function", "gdscript", tok), "return d")
            # `#` is no comment in the brace branch
            src = ["func f():", "\t# {", "\treturn 1"]
            self.assertEqual(T.signature_end(src, 0, 2, "gdscript"), 1)

    def test_script_class_header_only_in_the_product_rule(self):
        self.assertEqual(T.header_end(SCRIPT, 0, 5, "Type", "gdscript"), 2)
        self.assertEqual(T.body(SCRIPT, 0, 5, "Type", "gdscript", tok), "var hp := 3\nfunc _ready():\npass")
        with T.header_rule("shipped"):
            # no script-class rule, and no `{`/`;` in the span: the brace branch returns the start line
            self.assertEqual(T.header_end(SCRIPT, 0, 5, "Type", "gdscript"), 0)
            self.assertEqual(T.body(SCRIPT, 0, 5, "Type", "gdscript", tok),
                             "class_name Enemy\nextends Node2D\nvar hp := 3\nfunc _ready():\npass")

    def test_kind_reaches_the_header_rule(self):
        # the same span read as a Function takes the Python header rule (first `:` line), not the script header
        self.assertEqual(T.body(SCRIPT, 0, 5, "Function", "gdscript", tok), "pass")
        self.assertNotEqual(T.body(SCRIPT, 0, 5, "Function", "gdscript", tok),
                            T.body(SCRIPT, 0, 5, "Type", "gdscript", tok))

    def test_only_gdscript_texts_change(self):
        cases = (("rust", RS), ("python", PYS), ("go", RS), ("typescript", RS))
        want = {lang: T.body(src, 0, 2, "Function", lang, tok) for lang, src in cases}
        for rule in T.HEADER_RULES:
            with T.header_rule(rule):
                for lang, src in cases:
                    self.assertEqual(T.body(src, 0, 2, "Function", lang, tok), want[lang], (rule, lang))

    def test_docstring_not_skipped_for_gdscript(self):
        src = ["func f():", '\t"""x"""', "\treturn 1"]
        self.assertIn('"""x"""', T.body(src, 0, 2, "Function", "gdscript", tok))
        for rule in T.HEADER_RULES:
            with T.header_rule(rule):
                self.assertIn('"""x"""', T.body(src, 0, 2, "Function", "gdscript", tok))

    def test_state_restored_and_unknown_rule_rejected(self):
        with self.assertRaises(RuntimeError):
            with T.header_rule("shipped"):
                raise RuntimeError
        self.assertFalse(T._pre_fix)
        with self.assertRaises(ValueError):
            with T.header_rule("nope"):
                pass


class BodyCut(unittest.TestCase):
    def test_marks_queries_whose_expected_body_differs_between_the_rules(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            write(d / "co" / "c1" / "a.gd", "\n".join(GD) + "\n")
            write(d / "co" / "c1" / "s.gd", "\n".join(SCRIPT) + "\n")
            write(d / "co" / "c1" / "p.gd", "func g():\n\treturn 1\n")
            db = d / "c1.sqlite"
            con = sqlite3.connect(db)
            con.execute(f"CREATE TABLE nodes ({', '.join(D.E.NODE_COLS)})")
            for nid, kind, fp, end in (("f", "Function", "a.gd", 2), ("s", "Type", "s.gd", 5), ("p", "Function", "p.gd", 1)):
                con.execute(f"INSERT INTO nodes VALUES ({', '.join('?' * len(D.E.NODE_COLS))})",
                            (nid, kind, "x", nid, nid, fp, 0, end, "", "", "gdscript"))
            con.commit()
            con.close()
            c = SimpleNamespace(name="c1", db=db, qids=["q1", "q2", "q3"],
                                expected={"q1": {"f"}, "q2": {"s"}, "q3": {"p"}})
            with mock.patch.object(D.B, "counter_tokenizer", return_value=None), \
                    mock.patch.object(D.T, "token_counter", return_value=tok):
                cut = D.body_cut([c], Path("w"), "l6", d / "co")
        # f: dict literal moves the brace-rule header; s: script-class header; p: same under both rules
        self.assertEqual(cut, {("c1", "q1"): True, ("c1", "q2"): True, ("c1", "q3"): False})
        self.assertFalse(T._pre_fix)


# ---- E6: constants read from Rust ------------------------------------------------------------------
RERANK = """
pub const L6: VariantSpec = VariantSpec {{ name: "l6", betas: Betas {{ jina: {l6}, other: 1.0 }} }};
pub const QAT: VariantSpec = VariantSpec {{ name: "qat", betas: Betas {{ jina: {qat}, other: 2.0 }} }};
"""


class RustConstants(unittest.TestCase):
    def repo(self, files):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for rel, text in files.items():
            write(Path(tmp.name) / rel, text)
        return Path(tmp.name)

    def test_beta_parse_does_not_swap_qat_and_l6(self):
        repo = self.repo({"core-embed/src/rerank.rs": RERANK.format(l6="20.0", qat="5.0")})
        self.assertEqual(D.shipped_betas(repo), {"l6": 20.0, "qat": 5.0})
        repo = self.repo({"core-embed/src/rerank.rs": RERANK.format(l6="7.5", qat="40.0")})
        self.assertEqual(D.shipped_betas(repo), {"l6": 7.5, "qat": 40.0})

    def test_beta_parse_stops_without_a_match(self):
        repo = self.repo({"core-embed/src/rerank.rs": "pub const L6: VariantSpec = VariantSpec { name: \"x\" };"})
        with self.assertRaises(SystemExit):
            D.shipped_betas(repo)

    def test_default_floor_parse(self):
        repo = self.repo({"core-mcp/src/similarity.rs": "const JINA: f64 = 0.9;\nconst DEFAULT_FLOOR: f64 = 0.61;\n"})
        self.assertEqual(D.default_floor(repo), 0.61)
        D.default_floor()  # the real file parses

    def test_floors_for_gives_other_languages_the_default(self):
        repo = self.repo({"core-mcp/src/similarity.rs": "const DEFAULT_FLOOR: f64 = 0.61;\n"})
        cs = [SimpleNamespace(node_lang={"n1": "gdscript", "n2": "go", "n3": None})]
        f = D.floors_for(cs, repo)
        self.assertEqual(f["gdscript"], 0.61)
        self.assertEqual(f["go"], D.SFR.structured_floors()["go"])


class Guard(unittest.TestCase):
    REAL = (REPO / "core-mcp/src/nl_verdict_model.rs").read_text()

    def repo(self, text):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        write(Path(tmp.name) / "core-mcp/src/nl_verdict_model.rs", text)
        return Path(tmp.name)

    def test_real_file_passes(self):
        D.guard_learned_verdict()

    def test_table_entry_for_gdscript_stops(self):
        key = "pub const THRESHOLD_BY_LANGUAGE: [(&str, f64); 4] = [\n"
        self.assertIn(key, self.REAL)
        text = self.REAL.replace(key, key + '    ("gdscript", -1.0),\n')
        with self.assertRaises(SystemExit) as e:
            D.guard_learned_verdict(self.repo(text))
        self.assertIn("gdscript", str(e.exception))

    def test_doc_comment_naming_gdscript_does_not_stop(self):
        text = "//! mentions \"gdscript\" in prose\n" + self.REAL
        D.guard_learned_verdict(self.repo(text))


# ---- arm_rows -----------------------------------------------------------------------------------------
def out_row(i, top=0.7, positive=True, rank=1, corpus="c1"):
    return dict(id=f"q{i}", corpus=corpus, language="gdscript", mechanical=False, held_out=True, positive=positive,
                rank=rank, top=top, top_language="gdscript")


class ArmRows(unittest.TestCase):
    def test_rows_carry_rank_rr_hit_top_and_cut(self):
        outs = [out_row(0, rank=2), out_row(1, rank=None, positive=False, top=0.2)]
        rows = D.arm_rows("A", outs, {"gdscript": 0.5}, {("c1", "q0"): "n9"}, {("c1", "q0"): True})
        r = rows[("c1", "q0")]
        self.assertEqual((r["rank"], r["rr"], r["hit10"], r["top"], r["body_cut"]), (2, 0.5, 1.0, "n9", True))
        self.assertTrue(rows[("c1", "q1")]["below"])

    def test_a_query_without_a_row_stops(self):
        outs = [out_row(0), out_row(1, top=None), out_row(2)]
        with self.assertRaises(SystemExit) as e:
            D.arm_rows("A", outs, {"gdscript": 0.5}, {}, {})
        self.assertIn("no row", str(e.exception))
        with self.assertRaises(SystemExit):
            D.arm_rows("A", [out_row(0)], {}, {}, {})  # no floor for the language


# ---- decide() -----------------------------------------------------------------------------------------
def cmpd(mrr=(0.0, 0.0, 0.0), r10=0.0, cw=0.0):
    f = lambda p, lo, hi: dict(point=p, lo=lo, hi=hi)
    return dict(mrr=f(*mrr), r10=f(r10, r10, r10), cw_pos=f(cw, cw, cw))


class Decide(unittest.TestCase):
    def test_all_rules_pass(self):
        v, rules = D.decide(cmpd(mrr=(0.01, -0.02, 0.03)))
        self.assertEqual((v, all(rules.values())), ("NO EXCEPTION", True))

    def test_upper_bound_below_zero_is_exception_even_when_rules_pass(self):
        v, rules = D.decide(cmpd(mrr=(-0.02, -0.04, -0.001)))
        self.assertTrue(all(rules.values()))
        self.assertEqual(v, "GDSCRIPT EXCEPTION")

    def test_failed_rule_with_negative_point_is_exception(self):
        v, rules = D.decide(cmpd(mrr=(-0.02, -0.06, 0.01)))
        self.assertFalse(rules["R1"])
        self.assertEqual(v, "GDSCRIPT EXCEPTION")

    def test_failed_rule_with_nonnegative_point_is_inconclusive(self):
        v, rules = D.decide(cmpd(mrr=(0.0, -0.06, 0.05)))
        self.assertFalse(rules["R1"])
        self.assertEqual(v, "INCONCLUSIVE")
        v, rules = D.decide(cmpd(mrr=(0.01, 0.0, 0.05), cw=0.04))
        self.assertFalse(rules["R3"])
        self.assertEqual(v, "INCONCLUSIVE")

    def test_boundaries_pass(self):
        v, rules = D.decide(cmpd(mrr=(0.0, -0.05, 0.02), r10=-0.03, cw=0.03))
        self.assertEqual((v, rules), ("NO EXCEPTION", dict(R1=True, R2=True, R3=True)))
        v, rules = D.decide(cmpd(mrr=(0.0, -0.0501, 0.02)))
        self.assertFalse(rules["R1"])

    def test_r2_and_r3_each_fail_alone(self):
        self.assertFalse(D.decide(cmpd(mrr=(0.0, 0.0, 0.1), r10=-0.031))[1]["R2"])
        self.assertFalse(D.decide(cmpd(mrr=(0.0, 0.0, 0.1), cw=0.031))[1]["R3"])


# ---- read(): --decide-on, C1, C2, missing arms ---------------------------------------------------------
N_POS, N_ABS = 30, 10


def make_rows(arm, rank1_share, top_prefix, below_flip=False):
    rows = {}
    for i in range(N_POS + N_ABS):
        pos = i < N_POS
        rank1 = pos and i < rank1_share * N_POS
        rank = (1 if rank1 else 3) if pos else None
        below = (i == 0) if below_flip else False
        rows[("c1", f"q{i}")] = dict(
            arm=arm, id=f"q{i}", corpus="c1", language="gdscript", pop="NL", ho=True, positive=pos, rank1=rank1,
            below=below, misled=False, cw=bool((not below) and not (pos and rank1)), rank=rank,
            rr=(1.0 if rank1 else 1 / 3) if pos else 0.0, hit10=1.0 if pos else 0.0, top=f"{top_prefix}{i}", body_cut=False)
    return rows


class Read(unittest.TestCase):
    def run_read(self, quality, rules, decide_on, flip=None, tops=None):
        """quality: arm -> rank1 share of positives. Returns (exit code, verdict.json dict)."""
        tops = tops or {}
        out = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(out, ignore_errors=True))

        def arm_rows(name, outs, floors, tops_, cuts):
            prefix = tops.get(name, "x" if name in ("OFF", "L6", "L6-fixed") else "y")
            return make_rows(name, quality.get(name, 1.0), prefix, below_flip=(name == flip))

        a = argparse.Namespace(work=Path("w"), eval_dir=Path("e"), l6_cache=Path("c1"), qat_cache=Path("c2"),
                               header_rule=rules, decide_on=decide_on, resamples=200, out=out)
        stack = contextlib.ExitStack()
        with stack:
            stack.enter_context(mock.patch.object(D, "guard_learned_verdict"))
            stack.enter_context(mock.patch.object(D, "shipped_betas", return_value={"l6": 20.0, "qat": 5.0}))
            stack.enter_context(mock.patch.object(D.G, "setup", side_effect=lambda *x, **k: (
                [SimpleNamespace(name="c1", queries={}, qids=[], lists={})], None, {}, "sha")))
            stack.enter_context(mock.patch.object(D, "floors_for", return_value={}))
            stack.enter_context(mock.patch.object(D.B, "load_setup", return_value=(None, Path("x"))))
            stack.enter_context(mock.patch.object(D, "body_cut", return_value={}))
            stack.enter_context(mock.patch.object(D.L, "arm_outs", return_value=([], [])))
            stack.enter_context(mock.patch.object(D, "top_ids", return_value={}))
            stack.enter_context(mock.patch.object(D, "best_betas", return_value=dict(best=5.0, grid={})))
            stack.enter_context(mock.patch.object(D, "arm_rows", side_effect=arm_rows))
            code = 0
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                try:
                    D.read(a)
                except SystemExit as e:
                    code = e.code
        return code, json.loads((out / "verdict.json").read_text())

    # QAT is clearly worse than L6 on the pre-4.45 rule; the fixed (product) pair is equal
    Q = {"L6": 1.0, "QAT": 0.0, "L6-fixed": 1.0, "QAT-fixed": 1.0, "OFF": 0.5}

    def test_decide_on_python_uses_the_fixed_pair(self):
        code, res = self.run_read(self.Q, ["shipped", "python"], "python")
        self.assertEqual(code, 0)
        self.assertEqual(res["decide_on"], "python")
        self.assertEqual(res["verdict"], "NO EXCEPTION")
        self.assertIn("QAT-fixed - L6-fixed", res["compare"])
        self.assertIn("QAT - L6 (context)", res["compare"])

    def test_decide_on_shipped_uses_the_shipped_pair(self):
        code, res = self.run_read(self.Q, ["shipped", "python"], "shipped")
        self.assertEqual(code, 0)
        self.assertEqual(res["verdict"], "GDSCRIPT EXCEPTION")
        self.assertIn("QAT - L6", res["compare"])
        self.assertIn("QAT-fixed - L6-fixed (context)", res["compare"])

    def test_missing_decision_arms_stop(self):
        code, res = self.run_read(self.Q, ["shipped"], "python")
        self.assertEqual(code, 2)
        self.assertNotIn("verdict", res)
        self.assertEqual(res["stop"], ["decision arms (python header rule) not run"])

    def test_c1_warning_differing_in_an_arm_stops_without_verdict(self):
        code, res = self.run_read(self.Q, ["shipped", "python"], "python", flip="QAT-fixed")
        self.assertEqual(code, 2)
        self.assertNotIn("verdict", res)
        self.assertTrue(any(s.startswith("C1") for s in res["stop"]))

    def test_c2_equal_tops_stop_without_verdict(self):
        tops = {n: "x" for n in ("OFF", "L6", "QAT", "L6-fixed", "QAT-fixed")}
        code, res = self.run_read(self.Q, ["shipped", "python"], "python", tops=tops)
        self.assertEqual(code, 2)
        self.assertNotIn("verdict", res)
        self.assertTrue(any(s.startswith("C2") for s in res["stop"]))


if __name__ == "__main__":
    unittest.main()
