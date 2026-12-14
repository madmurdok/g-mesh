"""GM-763 teacher screen tests (docs/design/GM-763-teacher-screen.md sections 4, 5, 6, 8).
Synthetic fixtures only: no corpus data, no model download. torch and transformers are
replaced by small fakes where encode_main runs.

Run: python -m pytest eval/embedding/gm763/test_gm763_screen.py
"""

import json
import sys
import types
from argparse import Namespace
from pathlib import Path

import numpy as np
import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

import rerank_eval as R  # noqa: E402
import screen as S  # noqa: E402

TWO_CORPORA = ["ca", "cb"]
THREE_CORPORA = ["ca", "cb", "cc"]


# --- fixtures -------------------------------------------------------------------
def make_world(tmp, monkeypatch, corpora, node_counts=None, n_queries=14):
    """An eval dir with FIT and held-out queries, a stored REF run per corpus, and
    candidate_texts patched to synthetic nodes. Returns (work, eval_dir, info)."""
    monkeypatch.setattr(S, "CORPORA", corpora)
    work, eval_dir = Path(tmp) / "work", Path(tmp) / "eval"
    info = {}
    texts = {}
    for k, corpus in enumerate(corpora):
        n_nodes = (node_counts or {}).get(corpus, 3 + k)
        qdir = eval_dir / "queries"
        qdir.mkdir(parents=True, exist_ok=True)
        rows = [{"id": f"{corpus}-q{i}", "kind": "positive", "language": "go" if i % 2 else "rust",
                 "text": f"{'HELDOUT' if R.held_out(f'{corpus}-q{i}', False) else 'fit'} query number {i}"}
                for i in range(n_queries)]
        (qdir / f"{corpus}.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
        queries, hashes = R.load_queries(eval_dir, corpus)
        held = [q for q, v in queries.items() if v["held_out"]]
        fit = [q for q, v in queries.items() if not v["held_out"]]
        assert held and fit, "fixture ids must include both held-out and FIT rows"
        ids = [f"{corpus}-n{i}" for i in range(n_nodes)]
        langs = ["go" if i % 2 else "rust" for i in range(n_nodes)]
        texts[corpus] = (ids, langs, [f"node {corpus} word{i} " + "w " * (i + 2) for i in range(n_nodes)])
        d = work / "runs" / S.REF / corpus
        d.mkdir(parents=True)
        (d / "manifest.json").write_text(json.dumps({
            "nodeIdsSha256": S.ids_sha(ids), "nodeCount": n_nodes, "queryIds": list(queries),
            "queryFiles": hashes, "snapshotSha256": "snap", "dimension": 4}))
        (d / "rankings.jsonl").write_text("".join(
            json.dumps({"id": q, "expected": [ids[0]], "hits": [[ids[0], 0.9]]}) + "\n" for q in queries))
        info[corpus] = {"held": held, "fit": fit, "ids": ids, "queries": queries}
    monkeypatch.setattr(S, "candidate_texts", lambda db: texts[Path(db).stem])
    monkeypatch.setitem(sys.modules, "gm423_token_lengths", types.SimpleNamespace(form_text=None))
    return work, eval_dir, info


def run_prep(tmp, work, eval_dir):
    out = Path(tmp) / "prep"
    S.prep_main(Namespace(work=work, eval_dir=eval_dir, out=out))
    return out


class FakeTok:
    def __init__(self, seen):
        self.seen = seen
        self.eos_token_id = 1

    def __call__(self, texts, truncation=True, max_length=None, **_):
        self.seen.extend(texts)
        return {"input_ids": [list(range(2, 2 + max(1, len(t.split())))) for t in texts]}

    def convert_tokens_to_ids(self, _):
        return 2

    def convert_ids_to_tokens(self, i):
        return "t"


def encode_args(prep, out, **kw):
    base = dict(arm="T-q06", c4_base=None, prep=prep, out=out, device="cpu", hf_dir=str(Path(out).parent / "hf"),
                eta_limit_minutes=None, limit=None, batch_tokens=10**9, max_rows=10**9, drop_snapshot=False)
    base.update(kw)
    return Namespace(**base)


@pytest.fixture
def fake_encode(monkeypatch, tmp_path):
    """Patches everything encode_main needs from torch / transformers / the network. The
    returned dict records the texts the tokenizer and the model were given."""
    rec = {"tok": [], "embedded": []}
    monkeypatch.setitem(sys.modules, "torch", types.SimpleNamespace(
        __version__="fake", float32="float32", bfloat16="bfloat16",
        cuda=types.SimpleNamespace(get_device_name=lambda i: "none")))
    monkeypatch.setitem(sys.modules, "transformers", types.SimpleNamespace(__version__="fake"))
    monkeypatch.setattr(S, "torch_device", lambda name: types.SimpleNamespace(type="cpu", index=None))
    monkeypatch.setattr(S, "fetch_snapshot", lambda key, hf: tmp_path / "snap")
    monkeypatch.setattr(S, "c0_check", lambda *a: {"applies": False})
    monkeypatch.setattr(S, "load_tokenizer", lambda snap: FakeTok(rec["tok"]))
    monkeypatch.setattr(S, "load_model", lambda *a: object())

    def embed(model, tok, texts, device, max_tokens=S.MAX_TOKENS):
        rec["embedded"].extend(texts)
        return np.ones((len(texts), 1024), dtype=np.float32)

    monkeypatch.setattr(S, "embed_batch", embed)
    return rec


# --- C3: held-out rows never reach prep output, encode inputs or metrics ----------
def test_prep_writes_only_fit_queries(tmp_path, monkeypatch):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, TWO_CORPORA)
    prep = run_prep(tmp_path, work, eval_dir)
    man = json.loads((prep / "manifest.json").read_text())
    for corpus in TWO_CORPORA:
        held = set(info[corpus]["held"])
        q = [r["id"] for r in S.read_jsonl(prep / corpus / "queries.jsonl")]
        lab = [r["id"] for r in S.read_jsonl(prep / corpus / "labels.jsonl")]
        assert q == lab == info[corpus]["fit"]
        assert not held & set(q)
        assert not any("HELDOUT" in r["text"] for r in S.read_jsonl(prep / corpus / "queries.jsonl"))
        assert man["corpora"][corpus]["heldOutDropped"] == len(held)
        assert man["corpora"][corpus]["fitQueries"] == len(q)


def test_prep_stops_when_a_held_out_id_is_in_the_fit_list(tmp_path, monkeypatch):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, ["ca"])
    leaky = [info["ca"]["held"][0]] + info["ca"]["fit"]
    monkeypatch.setattr(S, "fit_query_ids", lambda man, queries: leaky)
    with pytest.raises(S.Stop):
        run_prep(tmp_path, work, eval_dir)


def test_prep_stops_when_candidate_ids_do_not_hash_to_the_reference(tmp_path, monkeypatch, capsys):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, ["ca"])
    ids, langs, texts = S.candidate_texts(work / "ca.sqlite")
    monkeypatch.setattr(S, "candidate_texts", lambda db: (ids[:-1], langs[:-1], texts[:-1]))
    with pytest.raises(S.Stop) as e:
        run_prep(tmp_path, work, eval_dir)
    assert e.value.code == S.STOP
    assert "C2" in capsys.readouterr().err


def test_prep_stops_when_query_files_differ_from_the_reference(tmp_path, monkeypatch):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, ["ca"])
    p = eval_dir / "queries" / "ca.jsonl"
    p.write_text(p.read_text() + json.dumps({"id": "extra", "kind": "positive", "language": "go", "text": "x"}) + "\n")
    with pytest.raises(S.Stop):
        run_prep(tmp_path, work, eval_dir)


def test_fit_query_ids_keeps_reference_order_and_drops_held_out():
    queries = {"a": {"held_out": False}, "b": {"held_out": True}, "c": {"held_out": False}}
    assert S.fit_query_ids({"queryIds": ["c", "b", "a"]}, queries) == ["c", "a"]


def test_load_prep_refuses_nodes_that_do_not_hash_to_the_prep_manifest(tmp_path, monkeypatch):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, TWO_CORPORA)
    prep = run_prep(tmp_path, work, eval_dir)
    S.load_prep(prep)
    nodes = S.read_jsonl(prep / "ca" / "nodes.jsonl")
    S.write_jsonl(prep / "ca" / "nodes.jsonl", nodes[:-1])
    with pytest.raises(S.Stop):
        S.load_prep(prep)


def test_encode_inputs_hold_no_held_out_text(tmp_path, monkeypatch, fake_encode):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, TWO_CORPORA)
    prep = run_prep(tmp_path, work, eval_dir)
    S.encode_main(encode_args(prep, tmp_path / "enc"))
    assert any("fit query" in t for t in fake_encode["tok"])
    assert not any("HELDOUT" in t for t in fake_encode["tok"] + fake_encode["embedded"])


def _score_args(prep, eval_dir, work, tmp, encoded=()):
    return Namespace(prep=prep, eval_dir=eval_dir, work=work, out=Path(tmp) / "score", encoded=list(encoded),
                     runs_out=None, c1_only=False)


def test_score_stops_on_a_held_out_id_in_the_labels(tmp_path, monkeypatch, capsys):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, ["ca"])
    prep = run_prep(tmp_path, work, eval_dir)
    rows = S.read_jsonl(prep / "ca" / "labels.jsonl")
    S.write_jsonl(prep / "ca" / "labels.jsonl", rows + [dict(rows[0], id=info["ca"]["held"][0])])
    with pytest.raises(S.Stop):
        S.score_main(_score_args(prep, eval_dir, work, tmp_path))
    assert "C3" in capsys.readouterr().err


def _encoded_dir(tmp, ids, query_ids):
    d = Path(tmp) / "encoded"
    (d / "ca").mkdir(parents=True)
    (d / "encode.json").write_text(json.dumps({
        "config": {"arm": "T-q06", "repo": "r", "revision": "v", "prompt": "p", "dtype": "float32",
                   "wordsShuffled": False, "maxTokens": 1},
        "dimension": 4, "c0": {"applies": False}}))
    S.write_vectors(d / "ca" / "vectors.bin", np.ones((len(ids), 4)))
    S.write_vectors(d / "ca" / "query_vectors.bin", np.ones((len(query_ids), 4)))
    (d / "ca" / "node_ids.txt").write_text("".join(i + "\n" for i in ids))
    (d / "ca" / "query_ids.txt").write_text("".join(i + "\n" for i in query_ids))
    return d


@pytest.mark.parametrize("variant", ["held-out id encoded", "FIT id missing"])
def test_score_stops_when_encoded_query_ids_are_not_exactly_the_fit_labels(tmp_path, monkeypatch, variant, capsys):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, ["ca"])
    prep = run_prep(tmp_path, work, eval_dir)
    monkeypatch.setattr(S, "c1", lambda *a: {"pass": True, "top10Unexcused": 0, "top10Swaps": 0,
                                               "expectedRankDiffs": 0, "ours": {"nl": "", "name": ""}})
    monkeypatch.setattr(S, "stored_outcomes", lambda *a: {})
    monkeypatch.setattr(S, "summary_line", lambda *a: "")
    fit = info["ca"]["fit"]
    qids = fit + [info["ca"]["held"][0]] if variant == "held-out id encoded" else fit[:-1]
    enc = _encoded_dir(tmp_path, info["ca"]["ids"], qids)
    with pytest.raises(S.Stop):
        S.score_main(_score_args(prep, eval_dir, work, tmp_path, [enc]))
    err = capsys.readouterr().err
    assert "C2 True" in err and "C3 False" in err


# --- pooling ---------------------------------------------------------------------
class FakeArray(np.ndarray):
    device = None

    def sum(self, dim=None, **kw):
        return np.ndarray.sum(self.view(np.ndarray), axis=dim)


def _fake_torch():
    return types.SimpleNamespace(arange=lambda n, device=None: np.arange(n))


def _expected_last_real_token(hidden, mask):
    return np.stack([hidden[i, np.nonzero(mask[i])[0][-1]] for i in range(len(mask))])


def _padded_batch(lengths, side, width=6, dim=3):
    rng = np.random.default_rng(7)
    hidden = rng.normal(size=(len(lengths), width, dim)).astype(np.float32)
    mask = np.zeros((len(lengths), width), dtype=np.int64)
    for i, n in enumerate(lengths):
        if side == "left":
            mask[i, width - n:] = 1
        else:
            mask[i, :n] = 1
    return hidden, mask


@pytest.mark.parametrize("side", ["left", "right"])
@pytest.mark.parametrize("backend", ["numpy-stub", "torch"])
def test_last_token_pool_takes_each_rows_last_real_token(side, backend, monkeypatch):
    hidden, mask = _padded_batch([6, 3, 1, 4], side)
    if backend == "torch":
        torch = pytest.importorskip("torch", reason="torch is not installed here; numpy stub variant runs instead")
        got = S.last_token_pool(torch.from_numpy(hidden), torch.from_numpy(mask)).numpy()
    else:
        monkeypatch.setitem(sys.modules, "torch", _fake_torch())
        got = np.asarray(S.last_token_pool(hidden.view(FakeArray), mask.view(FakeArray)))
    assert np.array_equal(got, _expected_last_real_token(hidden, mask))


# --- ranker parity ----------------------------------------------------------------
def test_rank_three_node_fixture_orders_by_cosine_and_breaks_ties_by_candidate_order():
    nv = np.array([[1, 0], [0, 1], [2, 0]], dtype=np.float32)  # n0 and n2 point the same way
    qv = np.array([[3, 0.1], [0, 5]], dtype=np.float32)
    got = S.rank(qv, nv)
    q0 = [float(qv[0] @ n / (np.linalg.norm(qv[0]) * np.linalg.norm(n))) for n in nv.astype(np.float64)]
    assert [list(i) for i, _ in got] == [[0, 2, 1], [1, 0, 2]]
    assert np.allclose(got[0][1], sorted(q0, reverse=True))
    assert np.allclose(got[1][1], [1.0, 0.0, 0.0])


def test_rank_scores_a_zero_vector_as_zero_and_keeps_at_most_kept_hits():
    nv = np.vstack([np.zeros((1, 3)), np.random.default_rng(1).normal(size=(150, 3))])
    got = S.rank(np.array([[1.0, 0, 0]]), nv)
    assert len(got[0][0]) == S.KEPT == 100
    assert got[0][1][0] >= got[0][1][-1]
    assert S.rank(np.zeros((1, 3)), nv)[0][1].max() == 0.0


def _ref_world(tmp, monkeypatch, stored_hits, scores_override=None):
    """One corpus, 12 nodes in 2 groups of identical vectors, 2 FIT queries; stored rankings
    given per query as [(node, score)]."""
    monkeypatch.setattr(S, "CORPORA", ["ca"])
    monkeypatch.setattr(S, "summary_line", lambda outs, keep: "")  # no bootstrap on 2 queries
    ids = [f"n{i}" for i in range(12)]
    nv = np.array([[1.0, 0.01 * (i // 2)] for i in range(12)])
    qv = np.array([[1.0, 0.0], [0.0, 1.0]])
    d = Path(tmp) / "runs" / S.REF / "ca"
    d.mkdir(parents=True)
    qids = ["q0", "q1"]
    (d / "manifest.json").write_text(json.dumps({"nodeIdsSha256": S.ids_sha(ids), "queryIds": qids,
                                                  "dimension": 2, "nodeCount": 12}))
    (d / "node_ids.txt").write_text("".join(i + "\n" for i in ids))
    S.write_vectors(d / "vectors.bin", nv)
    S.write_vectors(d / "query_vectors.bin", qv)
    (d / "rankings.jsonl").write_text("".join(
        json.dumps({"id": q, "expected": ["n0"], "hits": stored_hits[q]}) + "\n" for q in qids))
    labels = {q: {"corpus": "ca", "language": "go", "positive": True, "mechanical": False, "expected": ["n0"]}
              for q in qids}
    return Path(tmp), labels, {i: "go" for i in ids}, ids, nv, qv


def _own_hits(ids, nv, qv):
    h = S.rank_corpus(nv, qv, ids, ["q0", "q1"])
    return {q: [list(x) for x in v] for q, v in h.items()}


def test_c1_counts_no_swaps_when_stored_rankings_equal_ours(tmp_path, monkeypatch):
    ids = [f"n{i}" for i in range(12)]
    nv = np.array([[1.0, 0.01 * (i // 2)] for i in range(12)])
    qv = np.array([[1.0, 0.0], [0.0, 1.0]])
    work, labels, nlang, ids, nv, qv = _ref_world(tmp_path, monkeypatch, _own_hits(ids, nv, qv))
    r = S.c1(work, labels, nlang)
    assert (r["top10Swaps"], r["top10Unexcused"], r["expectedRankDiffs"]) == (0, 0, 0)
    assert r["fitQueries"] == 2


@pytest.mark.parametrize("gap,unexcused", [(1e-9, 0), (0.05, 2)])
def test_c1_excuses_a_swap_only_between_stored_scores_within_tie_tolerance(tmp_path, monkeypatch, gap, unexcused):
    ids = [f"n{i}" for i in range(12)]
    nv = np.array([[1.0, 0.01 * (i // 2)] for i in range(12)])
    qv = np.array([[1.0, 0.0], [0.0, 1.0]])
    stored = _own_hits(ids, nv, qv)
    h = stored["q0"]
    assert h[2][1] == h[3][1] or abs(h[2][1] - h[3][1]) < 1e-12  # n2/n3 are an exact tie in our ranking
    stored["q0"][2], stored["q0"][3] = [h[3][0], 0.5 + gap], [h[2][0], 0.5]
    work, labels, nlang, *_ = _ref_world(tmp_path, monkeypatch, stored)
    r = S.c1(work, labels, nlang)
    assert r["top10Swaps"] == 2
    assert r["top10Unexcused"] == unexcused
    assert r["pass"] is False  # the section 3 strings are not reproduced by a synthetic fixture


def test_c1_fails_when_the_expected_rank_differs(tmp_path, monkeypatch):
    ids = [f"n{i}" for i in range(12)]
    nv = np.array([[1.0, 0.01 * (i // 2)] for i in range(12)])
    qv = np.array([[1.0, 0.0], [0.0, 1.0]])
    stored = _own_hits(ids, nv, qv)
    stored["q1"] = [h for h in stored["q1"] if h[0] != "n0"] + [["n0", 0.0]]
    work, labels, nlang, *_ = _ref_world(tmp_path, monkeypatch, stored)
    assert S.c1(work, labels, nlang)["expectedRankDiffs"] == 1


# --- go rule (design section 4) ----------------------------------------------------
def deltas(nl_r10=(0.05, 0.04, 0.06), mrr=(0.03, 0.01, 0.05), per=None, name_r10=(0.0, -0.01, 0.01)):
    per = per if per is not None else {"go": 0.04, "python": 0.05, "rust": 0.06, "typescript": 0.03}
    return {"nl": {"raw": {"r10": nl_r10, "mrr": mrr, "perLangR10": per}}, "name": {"raw": {"r10": name_r10}}}


def test_go_rule_all_clauses_pass_is_go():
    g = S.go_rule(deltas())
    assert g["outcome"] == "go"
    assert g["clauses"] == {"G1": True, "G2": True, "G3": True, "G4": True}


def test_go_rule_g1_lower_bound_exactly_plus_three_points_passes():
    assert S.go_rule(deltas(nl_r10=(0.05, 0.03, 0.07)))["clauses"]["G1"] is True


def test_go_rule_unrounded_g1_lower_bound_0_029951_fails_even_though_it_displays_as_3_0():
    d = deltas(nl_r10=(0.05, 0.029951, 0.07))
    d["nl"]["r10Pts"] = [5.0, 3.0, 7.0]  # the rounded display field must not be read
    g = S.go_rule(d)
    assert g["clauses"]["G1"] is False
    assert g["outcome"] == "borderline"


def test_go_rule_borderline_needs_point_at_or_above_plus_three_and_lower_bound_below():
    assert S.go_rule(deltas(nl_r10=(0.035, 0.02, 0.05)))["outcome"] == "borderline"
    assert S.go_rule(deltas(nl_r10=(0.03, 0.01, 0.05)))["outcome"] == "borderline"
    assert S.go_rule(deltas(nl_r10=(0.029951, 0.01, 0.05)))["outcome"] == "no-go"
    assert S.go_rule(deltas(nl_r10=(-0.01, -0.03, 0.01)))["outcome"] == "no-go"


@pytest.mark.parametrize("override", [
    {"mrr": (0.03, 0.0, 0.05)},
    {"per": {"go": 0.04, "python": 0.05, "rust": -0.0301, "typescript": 0.03}},
    {"name_r10": (0.0, -0.02004, 0.01)},
])
def test_go_rule_borderline_G1_does_not_rescue_a_failing_g2_g3_or_g4(override):
    g = S.go_rule(deltas(nl_r10=(0.05, 0.02, 0.07), **override))
    assert g["outcome"] == "no-go"


def test_go_rule_g2_is_strictly_positive():
    assert S.go_rule(deltas(mrr=(0.03, 0.0, 0.05)))["clauses"]["G2"] is False
    assert S.go_rule(deltas(mrr=(0.03, 1e-6, 0.05)))["clauses"]["G2"] is True
    assert S.go_rule(deltas(mrr=(0.03, -0.001, 0.05)))["outcome"] == "no-go"


def test_go_rule_g3_floor_is_minus_three_points_per_language():
    ok = {"go": 0.04, "python": 0.05, "rust": -0.03, "typescript": 0.03}
    bad = dict(ok, rust=-0.0301)
    assert S.go_rule(deltas(per=ok))["clauses"]["G3"] is True
    g = S.go_rule(deltas(per=bad))
    assert g["clauses"]["G3"] is False and g["outcome"] == "no-go"


def test_go_rule_g4_lower_bound_floor_is_minus_two_points_unrounded():
    assert S.go_rule(deltas(name_r10=(0.0, -0.02, 0.01)))["clauses"]["G4"] is True
    assert S.go_rule(deltas(name_r10=(0.0, -0.0199, 0.01)))["clauses"]["G4"] is True
    g = S.go_rule(deltas(name_r10=(0.0, -0.02004, 0.01)))
    assert g["clauses"]["G4"] is False and g["outcome"] == "no-go"


def _outcome_rows(lang, ranks):
    return [{"language": lang, "positive": True, "mechanical": False, "held_out": False, "rank": r,
             "top": 0.5, "top_language": lang} for r in ranks]


def test_arm_metrics_raw_deltas_are_unrounded_and_the_pts_fields_are_their_rounding(monkeypatch):
    monkeypatch.setitem(R.SETTINGS, "bootstrap_seed", S.SEED)
    monkeypatch.setitem(R.SETTINGS, "bootstrap_resamples", 200)
    ref, cand = {}, {}
    for i, (rr_, cr) in enumerate([(1, 1), (1, 1), (1, None)]):
        o = _outcome_rows("go", [rr_])[0]
        ref[f"q{i}"] = dict(o, id=f"q{i}", corpus="c")
        cand[f"q{i}"] = dict(o, id=f"q{i}", corpus="c", rank=cr)
    m = S.arm_metrics(cand, {"ref": ref})
    nl_ = m["deltas"]["ref"]["nl"]
    point = nl_["raw"]["r10"][0]
    assert point == pytest.approx(-1 / 3, abs=1e-12)
    assert nl_["r10Pts"][0] == round(point * 100, 2) == -33.33
    assert nl_["raw"]["perLangR10"]["go"] == pytest.approx(-1 / 3, abs=1e-12)
    assert len(nl_["raw"]["r10"]) == 3


# --- verdict and the C4 gate --------------------------------------------------------
PASS = {"C1": {"pass": True}, "C4": {"applies": True, "pass": True}}


def test_verdict_go_picks_the_gated_arm_with_the_highest_delta_point():
    arms = {"T-q06": {"outcome": "go", "deltaPoint": 4.0}, "T-nec": {"outcome": "go", "deltaPoint": 6.5},
            "T-q4": {"outcome": "no-go", "deltaPoint": 9.0}}
    assert S.verdict(arms, PASS) == {"decision": "go", "teacher": "T-nec"}


def test_verdict_borderline_is_no_go_and_listed():
    arms = {"T-q06": {"outcome": "borderline", "deltaPoint": 4.0}, "T-nec": {"outcome": "no-go", "deltaPoint": 1.0}}
    assert S.verdict(arms, PASS) == {"decision": "no-go", "teacher": None, "borderline": ["T-q06"]}


def test_verdict_is_invalid_when_an_applicable_control_fails_even_with_a_go_arm():
    arms = {"T-q06": {"outcome": "go", "deltaPoint": 4.0}}
    v = S.verdict(arms, {"C1": {"pass": True}, "C4": {"applies": True, "pass": False}})
    assert v["decision"] == "invalid" and v["teacher"] is None and v["why"] == ["C4"]


def test_verdict_ignores_a_control_that_does_not_apply():
    arms = {"T-q06": {"outcome": "go", "deltaPoint": 4.0}}
    v = S.verdict(arms, {"C1": {"pass": True}, "C4": {"applies": False, "pass": False}})
    assert v["decision"] == "go"


GO_Q06 = {"decision": "go", "teacher": "T-q06"}


def test_c4_gate_keeps_go_when_c4_ran_on_the_teachers_model():
    v = S.c4_gate(GO_Q06, {"applies": True, "base": "T-q06", "pass": True})
    assert v["decision"] == "go" and v["c4OnTeacherModel"] is True


@pytest.mark.parametrize("teacher,c4", [
    ("T-nec", {"applies": True, "base": "T-q06", "pass": True}),
    ("T-q4", {"applies": True, "base": "T-q06", "pass": True}),
    ("T-q06", {"applies": True, "base": "T-q4", "pass": True}),
    ("T-q06", {"applies": False, "pass": True}),
])
def test_c4_gate_makes_go_pending_when_the_teachers_model_has_no_c4_run(teacher, c4):
    v = S.c4_gate({"decision": "go", "teacher": teacher}, c4)
    assert v["decision"] == "go-pending-c4" and v["c4OnTeacherModel"] is False and v["teacher"] == teacher


@pytest.mark.parametrize("v", [{"decision": "no-go", "teacher": None, "borderline": []},
                               {"decision": "invalid", "teacher": None, "why": ["C1"]}])
def test_c4_gate_leaves_other_decisions_untouched(v):
    assert S.c4_gate(v, {"applies": False}) == v


def test_c4_base_moves_the_control_to_the_other_gated_arms_model_and_prompt():
    spec = S.arm_spec("T-x-ws", "T-nec")
    assert (spec["model"], spec["prompt"], spec["base"]) == ("nomic-embed-code", S.NOMIC_QUERY, "T-nec")
    assert spec["words_shuffled"] is True
    assert S.arm_spec("T-x-ws")["model"] == "qwen3-0.6b"
    with pytest.raises(S.Stop):
        S.arm_spec("T-x-ws", "T-q06-web")  # informational, not gated
    with pytest.raises(S.Stop):
        S.arm_spec("T-q06", "T-nec")


# --- small helpers ------------------------------------------------------------------
def test_shuffle_words_keeps_the_words_and_is_deterministic_per_corpus():
    texts = ["alpha  beta\tgamma delta epsilon zeta eta theta", "one two three four five six seven"]
    a, b = S.shuffle_words(texts, "ca"), S.shuffle_words(texts, "ca")
    assert a == b
    assert a != S.shuffle_words(texts, "cb")
    for src, out in zip(texts, a):
        assert sorted(src.split()) == sorted(out.split()) and "  " not in out and "\t" not in out
    assert a != [" ".join(t.split()) for t in texts]


def test_plan_batches_longest_first_within_the_token_budget_and_row_cap():
    lengths = [5, 50, 7, 50, 1, 20, 20, 3]
    for budget, cap in [(100, 3), (60, 100), (10, 100)]:
        batches = S.plan_batches(lengths, budget, cap)
        assert sorted(i for b in batches for i in b) == list(range(len(lengths)))
        flat = [lengths[i] for b in batches for i in b]
        assert flat == sorted(flat, reverse=True)
        for b in batches:
            assert len(b) <= cap
            assert len(b) == 1 or len(b) * max(lengths[i] for i in b) <= budget


def test_checkpoint_resumes_same_config_and_stops_on_another(tmp_path, monkeypatch):
    monkeypatch.setattr(S, "CORPORA", TWO_CORPORA)
    p = tmp_path / "ck.pt"
    assert S.load_checkpoint(p, "cfgA") == {}
    nv, qv = np.ones((2, 3), dtype=np.float32), np.zeros((1, 3), dtype=np.float32)
    S.save_checkpoint(p, "cfgA", {"ca": (nv, qv)})
    got = S.load_checkpoint(p, "cfgA")
    assert list(got) == ["ca"] and np.array_equal(got["ca"][0], nv)
    with pytest.raises(S.Stop):
        S.load_checkpoint(p, "cfgB")


def test_read_vectors_stops_on_a_dimension_mismatch(tmp_path):
    S.write_vectors(tmp_path / "v.bin", np.ones((3, 4)))
    assert S.read_vectors(tmp_path / "v.bin", 4).shape == (3, 4)
    with pytest.raises(S.Stop):
        S.read_vectors(tmp_path / "v.bin", 5)


# --- encode: ETA gate and resume ----------------------------------------------------
def _padded(prep, corpus):
    """Padded tokens of one corpus when each side is a single batch: rows x longest row,
    with the fake tokenizer's length (whitespace words) and the T-q06 prompt on queries."""
    nodes = S.read_jsonl(prep / corpus / "nodes.jsonl")
    queries = S.read_jsonl(prep / corpus / "queries.jsonl")
    nl_ = [max(1, len(n["text"].split())) for n in nodes]
    ql = [max(1, len((S.ARMS["T-q06"]["prompt"] + q["text"]).split())) for q in queries]
    return len(nl_) * max(nl_) + len(ql) * max(ql)


def test_encode_resume_eta_counts_only_corpora_not_in_the_checkpoint(tmp_path, monkeypatch, fake_encode):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, THREE_CORPORA, {"ca": 6, "cb": 3, "cc": 2})
    prep = run_prep(tmp_path, work, eval_dir)
    out = tmp_path / "enc"
    S.encode_main(encode_args(prep, out))
    first = json.loads((out / "encode.json").read_text())
    total = sum(_padded(prep, c) for c in THREE_CORPORA)
    assert first["paddedTokens"] == first["paddedTokensThisAttempt"] == total

    done = S.load_checkpoint(out / "checkpoint.pt", first["configSha256"])
    assert sorted(done) == sorted(THREE_CORPORA)
    S.save_checkpoint(out / "checkpoint.pt", first["configSha256"], {"ca": done["ca"]})
    fake_encode["embedded"].clear()
    S.encode_main(encode_args(prep, out))
    second = json.loads((out / "encode.json").read_text())
    assert second["paddedTokens"] == total
    assert second["paddedTokensThisAttempt"] == total - _padded(prep, "ca")
    assert second["paddedTokensThisAttempt"] == _padded(prep, "cb") + _padded(prep, "cc")
    ca_texts = {n["text"] for n in S.read_jsonl(prep / "ca" / "nodes.jsonl")}
    assert not ca_texts & set(fake_encode["embedded"]), "a checkpointed corpus must not be encoded again"


def test_encode_stops_with_the_eta_exit_code_when_the_probe_projects_past_the_limit(tmp_path, monkeypatch, fake_encode):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, TWO_CORPORA, {"ca": 6, "cb": 6})
    prep = run_prep(tmp_path, work, eval_dir)
    clock = iter(range(1, 10**6))
    monkeypatch.setattr(S.time, "monotonic", lambda: float(next(clock)))
    with pytest.raises(SystemExit) as e:
        S.encode_main(encode_args(prep, tmp_path / "enc", max_rows=1, eta_limit_minutes=0.001))
    assert e.value.code == S.ETA_EXIT == 3
    assert json.loads((tmp_path / "enc" / "encode.json").read_text())["probe"]["etaMinutes"] > 0


def test_encode_runs_through_when_the_projection_is_within_the_limit(tmp_path, monkeypatch, fake_encode):
    work, eval_dir, _ = make_world(tmp_path, monkeypatch, TWO_CORPORA, {"ca": 6, "cb": 6})
    prep = run_prep(tmp_path, work, eval_dir)
    assert S.encode_main(encode_args(prep, tmp_path / "enc", max_rows=1, eta_limit_minutes=10**6)) == 0


# --- C4 rule in score_main ----------------------------------------------------------
N_C4_NODES = 14


def _arm_dir(tmp, arm, fit_ids, node_ids, hits):
    """Encoded dir whose FIT query i ranks its expected node (node 0) first when hits[i],
    else last (rank 14, outside the top 10)."""
    d = Path(tmp) / f"enc-{arm}"
    (d / "ca").mkdir(parents=True)
    (d / "encode.json").write_text(json.dumps({
        "config": {"arm": arm, "repo": "r", "revision": "v", "prompt": "p", "dtype": "float32",
                   "wordsShuffled": False, "maxTokens": 1},
        "dimension": N_C4_NODES, "c0": {"applies": False}}))
    nv = np.eye(N_C4_NODES)
    qv = np.zeros((len(fit_ids), N_C4_NODES))
    for i, hit in enumerate(hits):
        if hit:
            qv[i, 0] = 1.0
        else:
            qv[i, N_C4_NODES - 1], qv[i, 0] = 1.0, -0.1
    S.write_vectors(d / "ca" / "vectors.bin", nv)
    S.write_vectors(d / "ca" / "query_vectors.bin", qv)
    (d / "ca" / "node_ids.txt").write_text("".join(i + "\n" for i in node_ids))
    (d / "ca" / "query_ids.txt").write_text("".join(i + "\n" for i in fit_ids))
    return d


def _c4_run(tmp_path, monkeypatch, base_hit, x_hit, random_hit, arms=("T-q06", "T-x-ws")):
    work, eval_dir, info = make_world(tmp_path, monkeypatch, ["ca"], {"ca": N_C4_NODES})
    prep = run_prep(tmp_path, work, eval_dir)
    fit, ids = info["ca"]["fit"], info["ca"]["ids"]
    monkeypatch.setattr(S, "c1", lambda *a: {"pass": True, "top10Unexcused": 0, "top10Swaps": 0,
                                               "expectedRankDiffs": 0, "ours": {"nl": "", "name": ""}})
    monkeypatch.setattr(S, "summary_line", lambda *a: "")
    monkeypatch.setattr(S, "summary_text", lambda r: "")
    monkeypatch.setattr(S, "go_rule", lambda d: {"clauses": {}, "outcome": "no-go"})  # no name queries here
    labels, node_lang = S.load_labels(prep)

    def stored(work_, arm, labels_, node_lang_):
        return {q: {"id": q, "corpus": "ca", "language": labels_[q]["language"], "positive": True,
                    "mechanical": False, "held_out": False, "rank": 1 if (arm != "random" or random_hit) else None,
                    "top": 0.5, "top_language": "go"} for q in labels_}

    monkeypatch.setattr(S, "stored_outcomes", stored)
    hits = {"T-q06": base_hit, "T-x-ws": x_hit}
    encs = [_arm_dir(tmp_path, a, fit, ids, [hits[a]] * len(fit)) for a in arms]
    S.score_main(_score_args(prep, eval_dir, work, tmp_path, encs))
    return json.loads((tmp_path / "score" / "report.json").read_text())["validity"]["C4"]


def test_c4_passes_when_the_broken_arm_drops_more_than_c4_drop_and_random_is_low(tmp_path, monkeypatch):
    c4 = _c4_run(tmp_path, monkeypatch, base_hit=True, x_hit=False, random_hit=False)
    assert c4["xR10"] == 0.0 and c4["baseR10"] == 1.0 and c4["randomR10"] <= S.RANDOM_MAX
    assert c4["base"] == "T-q06" and c4["pass"] is True


def test_c4_fails_when_the_drop_is_too_small(tmp_path, monkeypatch):
    c4 = _c4_run(tmp_path, monkeypatch, base_hit=True, x_hit=True, random_hit=False)
    assert c4["baseR10"] - c4["xR10"] < S.C4_DROP and c4["pass"] is False


def test_c4_fails_when_random_is_above_random_max(tmp_path, monkeypatch):
    c4 = _c4_run(tmp_path, monkeypatch, base_hit=True, x_hit=False, random_hit=True)
    assert c4["randomR10"] > S.RANDOM_MAX and c4["pass"] is False


def test_score_stops_when_the_control_arm_is_scored_without_its_base(tmp_path, monkeypatch, capsys):
    with pytest.raises(S.Stop):
        _c4_run(tmp_path, monkeypatch, True, False, False, arms=("T-x-ws",))
    assert "T-q06" in capsys.readouterr().err
